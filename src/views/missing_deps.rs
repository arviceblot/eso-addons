use eframe::egui::{self, Layout, RichText};
use eso_addons_core::service::result::{AddonDepOption, AddonMap, MissingDepView};
use std::collections::BTreeMap;

use super::View;
use super::ui_helpers::{AddonResponse, AddonResponseType};

#[derive(Default)]
pub struct MissingDeps {
    /// Ordered by dependency directory so the list does not jump around.
    missing_deps: BTreeMap<String, MissingDepView>,
    addon_map: AddonMap,
    rev_addon_map: BTreeMap<String, i64>,
}
impl MissingDeps {
    pub fn new() -> Self {
        Self {
            ..Default::default()
        }
    }

    fn install_missing_ready(&self) -> bool {
        // ready to respond install is all options are marked as ignored or satisfied
        self.missing_deps
            .values()
            .all(|x| x.ignore || x.satisfied_by.is_some())
    }

    pub fn set_addons(&mut self, addon_map: AddonMap) {
        self.addon_map = addon_map;
        self.rev_addon_map.clear();
        for (k, v) in self.addon_map.iter() {
            self.rev_addon_map.insert(v.to_string(), *k);
        }
    }

    /// Replace the missing dependency list while keeping the user's choices
    /// (ignore / satisfied-by) for entries that are still missing.
    pub fn set_deps(&mut self, deps: Vec<AddonDepOption>) {
        let previous = std::mem::take(&mut self.missing_deps);
        for dep in deps.iter() {
            let dep_view = self
                .missing_deps
                .entry(dep.missing_dir.clone())
                .or_insert_with(|| MissingDepView::new(dep.required_by.clone()));
            dep_view.missing_dir.clone_from(&dep.missing_dir);
            dep_view.required_by.clone_from(&dep.required_by);
            if let Some(option_id) = dep.option_id {
                dep_view.options.insert(
                    option_id,
                    dep.option_name
                        .clone()
                        .unwrap_or_else(|| option_id.to_string()),
                );
            }
        }
        for (missing_dir, old) in previous {
            let Some(new) = self.missing_deps.get_mut(&missing_dir) else {
                continue;
            };
            new.ignore = old.ignore;
            if let Some(id) = old.satisfied_by
                && new.options.contains_key(&id)
            {
                new.satisfied_by = Some(id);
            }
        }
        // Default to the first option when the user has not chosen anything.
        for dep_view in self.missing_deps.values_mut() {
            if dep_view.satisfied_by.is_none() && !dep_view.ignore {
                dep_view.satisfied_by = dep_view.options.keys().next().copied();
            }
        }
    }
    fn install_new(&mut self) -> AddonResponse {
        // Install selected missing dep addons or set to ignore
        let vecs: Vec<MissingDepView> = self.missing_deps.values().cloned().collect();
        AddonResponse {
            missing_deps: vecs,
            response_type: AddonResponseType::InstallMissingDeps,
            ..Default::default()
        }
    }
}

impl View for MissingDeps {
    fn ui(
        &mut self,
        _ctx: &eframe::egui::Context,
        ui: &mut eframe::egui::Ui,
        _service: &mut eso_addons_core::service::AddonService,
    ) -> AddonResponse {
        let mut response = AddonResponse::default();

        // show missing deps when ready
        egui::Panel::top("top_panel")
            .show(ui, |ui| {
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Missing Dependencies").heading().strong());
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(self.install_missing_ready(), |ui| {
                            if ui
                                .button(RichText::new("Install").heading().strong())
                                .clicked()
                            {
                                response = self.install_new();
                            }
                        });
                    });
                });
                            ui.add_space(5.0);
                ui.label("Some installed addons have missing dependencies. Please select whether the missing dependency should be ignored, is already satisfied by an existing addon, or install one of the suggested addons.");
                ui.add_space(5.0);
            });

        if response.response_type != AddonResponseType::default() {
            return response;
        }

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (missing_dir, dep_opt) in self.missing_deps.iter_mut() {
                    ui.strong(missing_dir);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("Required By: {}", dep_opt.required_by));
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut dep_opt.ignore, "Ignore");
                        ui.add_enabled_ui(!dep_opt.ignore, |ui| {
                            // select from installed addons
                            ui.label("Already Installed:");
                            egui::ComboBox::from_id_salt(format!("satisfied_by_{missing_dir}"))
                                .selected_text(
                                    self.addon_map
                                        .get(&dep_opt.satisfied_by.unwrap_or(0))
                                        .unwrap_or(&String::new())
                                        .as_str(),
                                )
                                .width(200.0)
                                .show_ui(ui, |ui| {
                                    for (name, id) in self.rev_addon_map.iter() {
                                        let mut val = 0i64;
                                        ui.selectable_value(&mut val, *id, name);
                                        if val != 0 {
                                            dep_opt.satisfied_by = Some(val);
                                        }
                                    }
                                });
                            if !dep_opt.options.is_empty() {
                                // select from suggested addon
                                ui.label("Install Suggested:");
                                egui::ComboBox::from_id_salt(format!("opt_by_{missing_dir}"))
                                    .selected_text(
                                        dep_opt
                                            .options
                                            .get(&dep_opt.satisfied_by.unwrap_or(0))
                                            .unwrap_or(&String::new())
                                            .as_str(),
                                    )
                                    .width(200.0)
                                    .show_ui(ui, |ui| {
                                        for (opt_id, opt_name) in dep_opt.options.iter() {
                                            let mut val = 0;
                                            ui.selectable_value(&mut val, *opt_id, opt_name);
                                            if val != 0 {
                                                dep_opt.satisfied_by = Some(val);
                                            }
                                        }
                                    });
                            }
                        });
                    });
                    ui.separator();
                }
            });
        });
        response
    }
}
