use std::collections::HashSet;
use std::env;
use std::path::PathBuf;

use eframe::egui::{self, Button, Color32, RichText, ScrollArea, Stroke, Visuals, Window};
use eso_addons_core::config;
use eso_addons_core::service::AddonService;
use eso_addons_core::service::fs_util::{detect_folder_label, suggest_alternate_game_path};
use eso_addons_core::service::result::MinionBackupEntry;
use rfd::AsyncFileDialog;

use crate::views::View;
use crate::{REPO, VERSION};

use super::ui_helpers::{
    AddonResponse, AddonResponseType, InstalledAddonSource, PromisedValue, truncate_path_display,
};

/// TamrielTradeCentre addon id, required for the TTC PriceTable update.
const TTC_ADDON_ID: i64 = 1245;
/// HarvestMap-Data addon id, required for the HarvestMap data update.
const HM_DATA_ADDON_ID: i64 = 3034;

#[derive(Default)]
pub struct Settings {
    // opened_file: Option<PathBuf>,
    addon_dir_dialog: PromisedValue<Option<String>>,
    folder_update: Option<PromisedValue<()>>,
    pending_addon_path: Option<PathBuf>,

    // Add addon folder: button -> inline form
    add_folder_dialog: PromisedValue<Option<String>>,
    /// Whether the "Add Folder" inline form is expanded
    add_folder_expanded: bool,
    /// Text input buffer for the folder label
    add_folder_label_input: String,
    /// Path selected by the dialog (set before submitting)
    add_folder_path: Option<String>,
    add_folder_result: PromisedValue<i64>,

    // Minion import: scan -> select -> import
    minion_dialog: PromisedValue<Option<String>>,
    minion_import: Option<PromisedValue<()>>,
    minion_scan: Option<PromisedValue<Vec<MinionBackupEntry>>>,
    minion_selected: Option<usize>,

    backup_dialog: PromisedValue<Option<String>>,
    backup_process: Option<PromisedValue<()>>,

    restore_dialog: PromisedValue<Option<String>>,
    restore_process: Option<PromisedValue<()>>,

    clear_cache: Option<PromisedValue<()>>,

    installed_ids: HashSet<i64>,
}
impl Settings {
    pub fn set_installed_ids(&mut self, ids: HashSet<i64>) {
        self.installed_ids = ids;
    }

    /// Whether the add-folder workflow still has background work in flight.
    pub fn has_pending_work(&self) -> bool {
        self.add_folder_dialog.is_polling() || self.add_folder_result.is_polling()
    }

    fn poll(&mut self, service: &mut AddonService) -> AddonResponse {
        let mut response = AddonResponse::default();

        // poll promises

        // poll change addon dir dialog
        self.addon_dir_dialog
            .poll_recording(service, "Selecting addon directory");
        if self.addon_dir_dialog.is_ready() {
            self.addon_dir_dialog.handle();
            let value = self.addon_dir_dialog.value.as_ref().unwrap();
            if let Some(path) = value {
                // Point the active folder at the chosen path; config is
                // updated once the database write succeeds.
                let pending = PathBuf::from(path);
                self.pending_addon_path = Some(pending.clone());
                let update = self
                    .folder_update
                    .get_or_insert_with(PromisedValue::default);
                update.set(
                    service.detached(|s| async move { s.update_active_folder_path(pending).await }),
                );
            }
        }

        // Once the folder registry is updated, refresh the addon views.
        let update_failed = self
            .folder_update
            .as_mut()
            .and_then(|update| update.poll_recording(service, "Updating addon folder"))
            .is_some();
        if update_failed {
            self.folder_update = None;
            self.pending_addon_path = None;
        }
        if self
            .folder_update
            .as_ref()
            .is_some_and(|update| update.is_ready())
        {
            self.folder_update = None;
            if let Some(path) = self.pending_addon_path.take() {
                service.update_config(|config| config.addon_dir = path);
                service.save_config();
            }
            response.response_type = AddonResponseType::AddonsChanged;
        }

        // poll add folder dialog
        self.add_folder_dialog
            .poll_recording(service, "Selecting addon folder");
        if self.add_folder_dialog.is_ready() {
            self.add_folder_dialog.handle();
            // Store selected path and auto-detect label if input is empty
            if let Some(Some(path)) = self.add_folder_dialog.value.as_ref() {
                self.add_folder_path = Some(path.clone());
                if self.add_folder_label_input.is_empty() {
                    self.add_folder_label_input = detect_folder_label(&PathBuf::from(path));
                }
            }
        }

        // poll add folder result
        self.add_folder_result
            .poll_recording(service, "Adding addon folder");
        if self.add_folder_result.is_ready() {
            self.add_folder_result.handle();
            // Collapse form and clear state
            self.add_folder_expanded = false;
            self.add_folder_label_input.clear();
            self.add_folder_path = None;
            response.response_type = AddonResponseType::FoldersChanged;
        }

        // poll minion scan (auto-discovery)
        if let Some(minion_scan) = self.minion_scan.as_mut() {
            minion_scan.poll_recording(service, "Scanning for Minion backups");
            if minion_scan.is_ready() {
                let entries = minion_scan.value.as_ref().cloned().unwrap_or_default();
                if entries.is_empty() {
                    // No backups found; fall back to manual file dialog.
                    self.minion_scan = None;
                    self.minion_dialog.set_infallible(async move {
                        let dialog = AsyncFileDialog::new()
                            .add_filter("zip", &["zip"])
                            .set_directory(env::home_dir().unwrap_or_else(|| PathBuf::from(".")))
                            .pick_file()
                            .await;
                        dialog.map(|path| path.path().to_string_lossy().to_string())
                    });
                }
                // If backups found, keep minion_scan so UI can show the selection list.
            }
        }

        // poll minion file dialog (fallback or direct)
        self.minion_dialog
            .poll_recording(service, "Selecting Minion backup file");
        if self.minion_dialog.is_ready() {
            self.minion_dialog.handle();
            let value = self.minion_dialog.value.as_ref().unwrap();
            if let Some(path) = value {
                let path = PathBuf::from(path);
                let is_zip = path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
                let mut promise = PromisedValue::<()>::default();
                // If it's a zip file, use import_minion_backup; otherwise use the txt importer.
                if is_zip {
                    promise.set(
                        service.detached(|s| async move { s.import_minion_backup(&path).await }),
                    );
                } else {
                    promise.set(
                        service.detached(|s| async move { s.import_minion_file(&path).await }),
                    );
                }
                self.minion_import = Some(promise);
            }
            // Clear the scan state since we're no longer using it.
            self.minion_scan = None;
        }

        if let Some(minion_import) = self.minion_import.as_mut() {
            minion_import.poll_recording(service, "Importing Minion backup");
            if minion_import.is_ready() {
                self.minion_import = None;
                self.minion_scan = None;
                self.minion_selected = None;
                response.response_type = AddonResponseType::AddonsChanged;
            }
        }

        // poll backup file dialog
        self.backup_dialog
            .poll_recording(service, "Selecting backup file");
        if self.backup_dialog.is_ready() {
            self.backup_dialog.handle();
            let value = self.backup_dialog.value.as_ref().unwrap();
            if let Some(path) = value {
                let path = PathBuf::from(path);
                let mut promise = PromisedValue::<()>::default();
                promise.set(service.detached(|s| async move { s.backup_data(path).await }));
                self.backup_process = Some(promise);
            }
        }

        if let Some(backup_process) = self.backup_process.as_mut() {
            backup_process.poll_recording(service, "Backing up addon data");
            if backup_process.is_ready() {
                self.backup_process = None;
            }
        }

        // poll restore file dialog
        self.restore_dialog
            .poll_recording(service, "Selecting restore file");
        if self.restore_dialog.is_ready() {
            self.restore_dialog.handle();
            let value = self.restore_dialog.value.as_ref().unwrap();
            if let Some(path) = value {
                let path = PathBuf::from(path);
                let mut promise = PromisedValue::<()>::default();
                promise.set(service.detached(|s| async move { s.restore_backup(path).await }));
                self.restore_process = Some(promise);
            }
        }

        if let Some(restore_process) = self.restore_process.as_mut() {
            restore_process.poll_recording(service, "Restoring addon data");
            if restore_process.is_ready() {
                self.restore_process = None;
                response.response_type = AddonResponseType::AddonsChanged;
            }
        }

        if let Some(clear_cache) = self.clear_cache.as_mut() {
            clear_cache.poll_recording(service, "Clearing cache");
            if clear_cache.is_ready() {
                self.clear_cache = None;
                response.response_type = AddonResponseType::AddonsChanged;
            }
        }

        response
    }
}
impl View for Settings {
    fn ui(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        service: &mut AddonService,
    ) -> AddonResponse {
        let mut response = self.poll(service);
        let browse_suggested = suggest_alternate_game_path(&service.get_active_addon_dir_sync());
        let ttc_installed = self.installed_ids.contains(&TTC_ADDON_ID);
        let hm_installed = self.installed_ids.contains(&HM_DATA_ADDON_ID);
        ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                let style = service.config().style.clone();
                if ui.selectable_label(style == config::Style::Light, RichText::new("☀ Light").heading()).clicked() {
                    service.update_config(|config| config.style = config::Style::Light);
                    ctx.global_style_mut(|style| {
                        style.visuals = Visuals::light();
                    });
                } else if ui.selectable_label(style == config::Style::Dark, RichText::new("🌙 Dark").heading()).clicked() {
                    service.update_config(|config| config.style = config::Style::Dark);
                    ctx.global_style_mut(|style| {
                        style.visuals = Visuals::dark();
                    });
                } else if ui.selectable_label(style == config::Style::System, RichText::new("💻 System").heading()).clicked() {
                    service.update_config(|config| config.style = config::Style::System);
                }
                ui.label("requires app restart to take effect")
            });
            ui.add_space(5.0);
            let mut pixels_per_point = service.config().pixels_per_point;
            let mut pixels_changed = false;
            egui::ComboBox::from_label("UI Scale").selected_text(format!("{:.2?}x", pixels_per_point)).show_ui(ui, |ui| {
                pixels_changed |= ui.selectable_value(&mut pixels_per_point, 1.0, "1.0x").changed();
                pixels_changed |= ui.selectable_value(&mut pixels_per_point, 1.25, "1.25x").changed();
                pixels_changed |= ui.selectable_value(&mut pixels_per_point, 1.5, "1.5x").changed();
                pixels_changed |= ui.selectable_value(&mut pixels_per_point, 2.0, "2.0x").changed();
            });
            if pixels_changed {
                service.update_config(|config| config.pixels_per_point = pixels_per_point);
                ctx.set_pixels_per_point(pixels_per_point);
            }
            ui.add_space(5.0);

            ui.label(RichText::new("Game AddOn folder").heading());
            ui.add_space(5.0);
            egui::Frame::NONE.outer_margin(5.0).inner_margin(10.0).corner_radius(10.0).stroke(Stroke::new(1.0, Color32::DARK_GRAY)).show(ui, |ui|
            {
                ui.label(RichText::new("ℹ NOTE").strong());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        format!("Changing the addon folder will not move any previously installed addons! Any previously tracked addons will become unmanaged even if the folder is changed back. Use the folder selector in the sidebar to switch between folders.{}", if env::var("container").is_ok() { " Ensure the flatpak has permission for the chosen directory!"} else {""}),
                    );
                });
            });

            ui.add_space(5.0);
            ui.horizontal(|ui| {
                let addon_path = service.get_active_addon_dir_sync();
                if self.addon_dir_dialog.is_polling() {
                    // disabled button
                    ui.add_enabled(false, Button::new(RichText::new("🗁 Browse...").heading()));
                } else if ui.button(RichText::new("🗁 Browse...").heading()).clicked() {
                    self.addon_dir_dialog.set_infallible(async move {
                        let dialog = AsyncFileDialog::new()
                            .set_directory(addon_path)
                            .pick_folder()
                            .await;
                        dialog.map(|path| path.path().to_string_lossy().to_string())
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(service.get_active_addon_dir_sync().to_string_lossy());
                });
            });
            ui.add_space(5.0);
            if !self.add_folder_expanded {
                if ui
                    .button(RichText::new("➕ Add Folder").heading())
                    .clicked()
                {
                    self.add_folder_expanded = true;
                    self.add_folder_label_input.clear();
                    self.add_folder_path = None;
                }
            } else {
                // Inline form for adding a folder
                ui.horizontal(|ui| {
                    ui.label("Label:");
                    ui.text_edit_singleline(&mut self.add_folder_label_input);
                });
                ui.horizontal(|ui| {
                    if let Some(ref path) = self.add_folder_path {
                        ui.label(RichText::new(truncate_path_display(path)).weak());
                    } else {
                        ui.label(RichText::new("No folder selected").weak());
                    }
                    if ui.button("🗁 Browse").clicked() {
                        let suggested = browse_suggested;
                        self.add_folder_dialog.set_infallible(async move {
                            let dialog = AsyncFileDialog::new().set_title("Select addon folder");
                            let dialog = if let Some(suggested) = suggested {
                                dialog.set_directory(&suggested)
                            } else {
                                dialog
                            };
                            dialog
                                .pick_folder()
                                .await
                                .map(|path| path.path().to_string_lossy().to_string())
                        });
                    }
                });
                ui.horizontal(|ui| {
                    let label_ok = !self.add_folder_label_input.trim().is_empty();
                    let path_ok = self.add_folder_path.is_some();
                    if ui
                        .add_enabled(label_ok && path_ok, Button::new("Confirm"))
                        .clicked()
                    {
                        let label = self.add_folder_label_input.trim().to_string();
                        let path = self.add_folder_path.clone().expect(
                            "add_folder_path should be Some; button is only enabled when path is set",
                        );
                        self.add_folder_result.set(service.detached(|s| async move {
                            s.add_addon_folder(label, PathBuf::from(path)).await
                        }));
                    }
                    if ui.button("Cancel").clicked() {
                        self.add_folder_expanded = false;
                        self.add_folder_label_input.clear();
                        self.add_folder_path = None;
                    }
                });
            }
            ui.add_space(5.0);
            ui.separator();
            ui.add_space(5.0);

            ui.label(RichText::new("Updates").heading());
            ui.add_space(5.0);
            let mut draft = (*service.config()).clone();
            let mut updates_changed = false;
            ui.horizontal(|ui| {
                updates_changed |= ui
                    .checkbox(
                        &mut draft.update_on_launch,
                        "Check for addon updates on launch",
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                egui::ComboBox::from_label("TTC Region")
                    .selected_text(format!("{:?}", draft.ttc_region))
                    .show_ui(ui, |ui| {
                        updates_changed |= ui
                            .selectable_value(
                                &mut draft.ttc_region,
                                config::TTCRegion::NA,
                                "NA",
                            )
                            .changed();
                        updates_changed |= ui
                            .selectable_value(
                                &mut draft.ttc_region,
                                config::TTCRegion::EU,
                                "EU",
                            )
                            .changed();
                        updates_changed |= ui
                            .selectable_value(
                                &mut draft.ttc_region,
                                config::TTCRegion::ALL,
                                "All",
                            )
                            .changed();
                    });
            });
            ui.horizontal(|ui| {
                updates_changed |= ui
                    .checkbox(&mut draft.update_ttc_pricetable, "Update TTC PriceTable")
                    .changed();
                ui.label("(requires TamrielTradeCentre to be installed)");
            });
            if draft.update_ttc_pricetable && !ttc_installed {
                install_warning(ui, &mut response, "TamrielTradeCentre", TTC_ADDON_ID);
            }
            if let Some(last) = draft.ttc_download_last {
                ui.weak(format!(
                    "Last PriceTable download: {}",
                    last.format("%Y-%m-%d %H:%M UTC")
                ));
            }
            ui.horizontal(|ui| {
                updates_changed |= ui
                    .checkbox(&mut draft.update_hm_data, "Update HarvestMap data")
                    .changed();
                ui.label("(requires HarvestMap-Data to be installed)");
            });
            if draft.update_hm_data && !hm_installed {
                install_warning(ui, &mut response, "HarvestMap-Data", HM_DATA_ADDON_ID);
            }
            if let Some(last) = draft.hm_last_sync {
                ui.weak(format!(
                    "Last HarvestMap sync: {}",
                    last.format("%Y-%m-%d %H:%M UTC")
                ));
            }
            ui.horizontal(|ui| {
                updates_changed |= ui
                    .add_enabled(
                        service.git_available,
                        egui::Checkbox::new(
                            &mut draft.pull_git_repositories,
                            "Pull Git repositories",
                        ),
                    )
                    .changed();
                ui.label("(requires Git to be available in PATH)");
            });
            if updates_changed {
                service.update_config(|config| *config = draft);
                service.save_config();
            }
            ui.add_space(5.0);
            ui.separator();
            ui.add_space(5.0);

            ui.label(RichText::new("Import from Minion").heading());
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("To import addons managed by minion, first create a new backup in minion. Click the button below to auto-detect available backups, or manually select a backup file.");
            });
            // TODO: add wiki page to github repo with info on how to backup, how to find backup folder
            // ui.label("For additional help, check this link.");
            ui.add_space(5.0);

            // Determine the current minion state
            let importing = self.minion_import.is_some();
            let scanning = self.minion_scan.as_ref().is_some_and(|s| s.is_polling());
            let scan_ready = self.minion_scan.as_ref().is_some_and(|s| {
                s.is_ready() && s.value.as_ref().is_some_and(|v| !v.is_empty())
            });

            if importing {
                // Import in progress
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_enabled(
                        false,
                        egui::Button::new(RichText::new("Importing...").heading()),
                    );
                });
            } else if scanning {
                // Scanning in progress
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_enabled(
                        false,
                        egui::Button::new(RichText::new("Scanning for backups...").heading()),
                    );
                });
            } else if scan_ready {
                // Show selection list in a window
                let entries = self.minion_scan.as_ref().unwrap().value.as_ref().unwrap().clone();
                Window::new("Minion Backups")
                    .collapsible(false)
                    .resizable(true)
                    .default_size([400.0, 300.0])
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label(RichText::new("Select a backup to import:").strong());
                        ui.separator();

                        ScrollArea::vertical().show(ui, |ui| {
                            for (i, entry) in entries.iter().enumerate() {
                                let env_label = match entry.environment {
                                    eso_addons_core::service::result::MinionEnvironment::Live => "Live",
                                    eso_addons_core::service::result::MinionEnvironment::Beta => "PTS",
                                };

                                if ui
                                    .selectable_value(&mut self.minion_selected, Some(i), format!("{} ({})", entry.label, env_label))
                                    .clicked()
                                {
                                    // Selection changed; handled on Import button click
                                }
                            }
                        });

                        ui.separator();
                        ui.horizontal(|ui| {
                            if ui.button("Cancel").clicked() {
                                self.minion_scan = None;
                                self.minion_selected = None;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Browse...").clicked() {
                                    // Fallback: clear scan and open manual file dialog
                                    self.minion_scan = None;
                                    self.minion_dialog.set_infallible(async move {
                                        let dialog = AsyncFileDialog::new()
                                            .add_filter("zip", &["zip"])
                                            .set_directory(env::home_dir().unwrap_or_else(|| PathBuf::from(".")))
                                            .pick_file()
                                            .await;
                                        dialog.map(|path| path.path().to_string_lossy().to_string())
                                    });
                                }
                                if ui.button("Import").clicked()
                                    && let Some(idx) = self.minion_selected
                                    && idx < entries.len()
                                {
                                    let path = entries[idx].path.clone();
                                    let mut promise = PromisedValue::<()>::default();
                                    promise.set(service.detached(|s| async move { s.import_minion_backup(&path).await }));
                                    self.minion_import = Some(promise);
                                    self.minion_scan = None;
                                }
                            });
                        });
                    });
                // Disable the main button while the selection window is open
                ui.add_enabled(false, Button::new(RichText::new("Import from Minion...").heading()));
            } else if self.minion_dialog.is_polling() {
                // Manual file dialog open
                ui.add_enabled(
                    false,
                    Button::new(RichText::new("Import from Minion...").heading()),
                );
            } else if ui
                .button(RichText::new("Import from Minion...").heading())
                .clicked()
            {
                // Trigger auto-scan
                let mut promise = PromisedValue::<Vec<MinionBackupEntry>>::default();
                promise.set(service.detached(|s| async move { s.scan_minion_backups().await }));
                self.minion_scan = Some(promise);
                self.minion_selected = None;
            }

            ui.add_space(5.0);
            ui.separator();
            ui.add_space(5.0);

            ui.label(RichText::new("Troubleshooting").heading());
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Backup").heading()).clicked() {
                    // open backup file dialog
                    self.backup_dialog.set_infallible(async move {
                        let dialog = AsyncFileDialog::new()
                            .add_filter("json", &["json"])
                            .set_directory(env::home_dir().unwrap_or_else(|| PathBuf::from(".")))
                            .save_file()
                            .await;
                        dialog.map(|path| path.path().to_string_lossy().to_string())
                    });
                }
                if ui.button(RichText::new("Restore").heading()).clicked() {
                    // open restore file dialog
                    self.restore_dialog.set_infallible(async move {
                        let dialog = AsyncFileDialog::new()
                            .add_filter("json", &["json"])
                            .set_directory(env::home_dir().unwrap_or_else(|| PathBuf::from(".")))
                            .pick_file()
                            .await;
                        dialog.map(|path| path.path().to_string_lossy().to_string())
                    });
                }
                ui.hyperlink_to("Logs", eso_addons_core::config::Config::default_config_dir().to_string_lossy());
            });
            ui.add_space(5.0);
            if self.clear_cache.as_ref().is_some_and(|x| x.is_polling()) {
                ui.add_enabled(false, egui::Button::new(RichText::new("Clearing...").heading()));
            }
            else if ui.button(RichText::new("Clear Cache").heading()).clicked() {
                let mut promise = PromisedValue::<()>::default();
                promise.set(service.detached(|s| async move { s.clear_cache().await }));
                self.clear_cache = Some(promise);
            }
            ui.add_space(5.0);
            if let Some(repo) = REPO {
                ui.hyperlink_to("Report an issue", format!("{repo}/issues"));
            }
            ui.add_space(5.0);
            // log button to open log output window
            // TODO: Enable when egui_tracing updated to support newer egui
            // if ui.button("Logs").clicked() {
            //     ctx.show_viewport_immediate(
            //         egui::ViewportId::from_hash_of("log_viewport"),
            //         egui::ViewportBuilder::default()
            //             .with_title("Logs")
            //             .with_resizable(true)
            //             .with_inner_size([800.0, 600.0]),
            //         |ctx, class| {
            //             assert!(
            //                 class == egui::ViewportClass::Immediate,
            //                 "This egui backend doesn't support multiple viewports"
            //             );
            //             egui::CentralPanel::default().show_inside(ui, |ui| {
            //                 ui.add(egui_tracing::Logs::new(self.collector.clone()))
            //             });
            //         },
            //     );
            // }
            ui.add_space(5.0);
            ui.separator();
            ui.add_space(5.0);

            ui.label(RichText::new("About").heading());
            ui.add_space(5.0);
            ui.label(format!("Version: {VERSION}"));
            if let Some(repo) = REPO {
                ui.hyperlink_to(" GitHub", repo);
            }
        });

        response
    }
}

/// Warn that an update is enabled without its addon installed, with a link to
/// open the addon's detail view to install it.
fn install_warning(ui: &mut egui::Ui, response: &mut AddonResponse, name: &str, addon_id: i64) {
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("⚠ {name} is not installed; this update won't take effect without it."),
        );
        if ui.link(format!("Install {name}")).clicked() {
            response.addon_id = addon_id;
            response.source = InstalledAddonSource::Esoui { esoui_id: addon_id };
            response.response_type = AddonResponseType::AddonName;
        }
    });
}
