use eframe::egui::{self, Layout, RichText, TextWrapMode};
use eso_addons_core::service::AddonService;
use eso_addons_core::service::result::AddonShowDetails;
use strum::IntoEnumIterator;
use tracing::log::info;

use super::{
    View,
    ui_helpers::{
        AddonResponse, AddonResponseType, InstalledAddonRow, InstalledAddonSource,
        InstalledAddonTable, InstalledSort, sort_installed_addons,
    },
};

const LIBRARY_CATEGORY: &str = "Libraries";

/// Filter by source in the unified installed view.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum SourceFilter {
    #[default]
    All,
    Esoui,
    Local,
    Git,
}

impl SourceFilter {
    fn label(&self) -> &'static str {
        match self {
            SourceFilter::All => "All",
            SourceFilter::Esoui => "ESOUI",
            SourceFilter::Local => "Local",
            SourceFilter::Git => "Git",
        }
    }

    fn iter() -> impl Iterator<Item = SourceFilter> {
        [
            SourceFilter::All,
            SourceFilter::Esoui,
            SourceFilter::Local,
            SourceFilter::Git,
        ]
        .into_iter()
    }

    fn matches(&self, source: &InstalledAddonSource) -> bool {
        matches!(
            (self, source),
            (SourceFilter::All, _)
                | (SourceFilter::Esoui, InstalledAddonSource::Esoui { .. })
                | (SourceFilter::Local, InstalledAddonSource::Local { .. })
                | (SourceFilter::Git, InstalledAddonSource::Git { .. })
        )
    }
}

impl std::fmt::Display for SourceFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.label())
    }
}

/// Inputs that invalidate the derived row lists.
type DerivedKey = (String, SourceFilter, InstalledSort, bool);

/// Row indices (into `Installed::addons`) for each rendered table.
#[derive(Default)]
struct DerivedRows {
    all: Vec<usize>,
    libraries: Vec<usize>,
    regular: Vec<usize>,
}

#[derive(Default)]
pub struct Installed {
    // -- Unified addon list --
    addons: Vec<InstalledAddonRow>,
    filter: String,
    sort: InstalledSort,
    prev_sort: InstalledSort,
    ascending: bool,
    prev_ascending: bool,

    // -- Source filter --
    source_filter: SourceFilter,

    // -- Derived state, rebuilt only when an input changes --
    derived: DerivedRows,
    derived_key: Option<DerivedKey>,
}

impl Installed {
    pub fn new() -> Installed {
        Installed {
            addons: vec![],
            filter: Default::default(),
            sort: InstalledSort::Name,
            prev_sort: InstalledSort::Id,
            ascending: InstalledSort::Name.default_ascending(),
            prev_ascending: InstalledSort::Name.default_ascending(),
            source_filter: SourceFilter::All,
            derived: DerivedRows::default(),
            derived_key: None,
        }
    }

    /// Set addons from all three sources, preserving the user's current
    /// filter, source selection and sort order.
    pub fn set_addons(
        &mut self,
        esoui: Vec<AddonShowDetails>,
        local: Vec<InstalledAddonRow>,
        git: Vec<InstalledAddonRow>,
    ) {
        let mut all: Vec<InstalledAddonRow> = esoui.into_iter().map(Into::into).collect();
        all.extend(local);
        all.extend(git);

        self.addons = all;
        self.derived_key = None;
    }

    // -- Sort/filter helpers --

    fn get_updateable_count(&self) -> usize {
        self.addons.iter().filter(|x| x.is_upgradable).count()
    }

    /// Get ESOUI addon IDs that are upgradable.
    fn get_upgradable_esoui_ids(&self) -> Vec<i64> {
        self.addons
            .iter()
            .filter(|a| a.is_upgradable && matches!(a.source, InstalledAddonSource::Esoui { .. }))
            .map(|a| a.id)
            .collect()
    }

    /// Get Git repo IDs that are upgradable.
    fn get_upgradable_git_repo_ids(&self) -> Vec<i64> {
        self.addons
            .iter()
            .filter_map(|a| {
                if !a.is_upgradable {
                    return None;
                }
                match &a.source {
                    InstalledAddonSource::Git { repo_id, .. } => Some(*repo_id),
                    _ => None,
                }
            })
            .collect()
    }

    /// Keep the ascending flag in sync with the active sort column after a
    /// header click.
    fn sync_sort(&mut self) {
        if self.prev_sort != self.sort {
            self.ascending = self.sort.default_ascending();
        }
        self.prev_sort = self.sort;
        self.prev_ascending = self.ascending;
    }

    /// Recompute sorted/filtered row indices only when an input changed.
    fn ensure_derived(&mut self) {
        let key = (
            self.filter.clone(),
            self.source_filter,
            self.sort,
            self.ascending,
        );
        if self.derived_key.as_ref() == Some(&key) {
            return;
        }
        info!("Sorting installed addons");
        sort_installed_addons(&mut self.addons, self.sort, self.ascending);

        let needle = self.filter.to_lowercase();
        let mut derived = DerivedRows::default();
        for (index, addon) in self.addons.iter().enumerate() {
            if !self.source_filter.matches(&addon.source) {
                continue;
            }
            if !needle.is_empty() && !addon.name.to_lowercase().contains(&needle) {
                continue;
            }
            derived.all.push(index);
            if addon.category == LIBRARY_CATEGORY {
                derived.libraries.push(index);
            } else {
                derived.regular.push(index);
            }
        }
        self.derived = derived;
        self.derived_key = Some(key);
    }
}

impl View for Installed {
    fn ui(
        &mut self,
        _ctx: &egui::Context,
        ui: &mut egui::Ui,
        service: &mut AddonService,
    ) -> AddonResponse {
        let mut response = AddonResponse::default();

        let total = self.addons.len();
        if total == 0 {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.heading("No addons installed!");
                })
            });
            return response;
        }

        // Top panel: title and actions
        // Compute folder breadcrumb outside egui render closure to avoid
        // block_in_place interfering with layout.
        let folder_breadcrumb = {
            let active_dir = service.get_active_addon_dir_sync();
            active_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| format!("📁 {n}"))
        };
        egui::Panel::top("installed_top").show(ui, |ui| {
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Installed - {total} addons")).heading());
                if let Some(breadcrumb) = &folder_breadcrumb {
                    ui.label(RichText::new(breadcrumb).small().weak());
                }
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    let updateable_count = self.get_updateable_count();
                    if updateable_count > 0
                        && ui.button(RichText::new("⮉ Update All").heading()).clicked()
                    {
                        let update_ids = self.get_upgradable_esoui_ids();
                        response.response_type = AddonResponseType::UpdateMultiple;
                        response.addon_ids = update_ids;
                        response.git_repo_ids = self.get_upgradable_git_repo_ids();
                    }
                    if ui
                        .button(RichText::new("🔄 Check for Updates").heading())
                        .clicked()
                    {
                        response.response_type = AddonResponseType::CheckUpdate;
                    }
                });
            });

            ui.add_space(5.0);
        });

        // shortcut any overriding response before content (update, etc.)
        if response.response_type != AddonResponseType::default() {
            return response;
        }

        self.sync_sort();
        self.ensure_derived();

        egui::CentralPanel::default().show(ui, |ui| {
            response = self.render_content(ui);
        });

        response
    }
}

impl Installed {
    /// Render the unified installed addons content.
    fn render_content(&mut self, ui: &mut egui::Ui) -> AddonResponse {
        let mut response = AddonResponse::default();

        if self.addons.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("No addons installed.").weak());
            });
            return response;
        }

        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("installed_sort")
                .selected_text(format!("Sort: {}", self.sort.to_string().to_uppercase()))
                .show_ui(ui, |ui| {
                    ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                    ui.set_min_width(60.0);
                    for s in InstalledSort::iter() {
                        ui.selectable_value(&mut self.sort, s, s.to_string());
                    }
                });
            egui::ComboBox::from_id_salt("installed_source")
                .selected_text(format!(
                    "Source: {}",
                    self.source_filter.to_string().to_uppercase()
                ))
                .show_ui(ui, |ui| {
                    ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                    ui.set_min_width(60.0);
                    for sf in SourceFilter::iter() {
                        let count = self.addons.iter().filter(|a| sf.matches(&a.source)).count();
                        let label = format!("{} ({})", sf.label(), count);
                        ui.selectable_value(&mut self.source_filter, sf, label);
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Search installed addons ..."),
            );
            if ui.button("🗙").clicked() {
                self.filter.clear();
            }
        });
        ui.add_space(3.0);

        // The filter/source may have changed this frame.
        self.ensure_derived();

        if self.derived.all.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("No matching addons.").weak());
            });
            return response;
        }

        if self.filter.is_empty() {
            // Render libraries in a separate bottom panel to avoid widget ID conflicts.
            if !self.derived.libraries.is_empty() {
                egui::Panel::bottom("installed_libraries")
                    .resizable(true)
                    .default_size(200.0)
                    .show(ui, |ui| {
                        ui.add_space(5.0);
                        ui.heading(format!(
                            "Libraries - {} addons",
                            self.derived.libraries.len()
                        ));
                        ui.add_space(5.0);
                        let lib_response = InstalledAddonTable::new(
                            &self.addons,
                            &self.derived.libraries,
                        )
                        .ui(ui, &mut self.sort, &mut self.ascending);
                        if lib_response.response_type != AddonResponseType::default() {
                            response = lib_response;
                        }
                    });
            }

            let table_response = InstalledAddonTable::new(&self.addons, &self.derived.regular).ui(
                ui,
                &mut self.sort,
                &mut self.ascending,
            );
            if table_response.response_type != AddonResponseType::default() {
                response = table_response;
            }
        } else {
            let table_response = InstalledAddonTable::new(&self.addons, &self.derived.all).ui(
                ui,
                &mut self.sort,
                &mut self.ascending,
            );
            if table_response.response_type != AddonResponseType::default() {
                response = table_response;
            }
        }

        response
    }
}
