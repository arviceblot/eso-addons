use std::collections::HashMap;

use super::{
    ResetView, View,
    ui_helpers::{AddonResponse, AddonTable, PromisedValue, Sort},
};
use eframe::egui::{self, TextWrapMode};
use eso_addons_core::service::{
    AddonService,
    result::{AddonShowDetails, CategoryResult},
};
use strum::IntoEnumIterator;
use tracing::log::info;

#[derive(Default)]
pub struct Search {
    search: String,
    is_init: bool,
    get_categories: PromisedValue<Vec<CategoryResult>>,
    categories: HashMap<i64, CategoryResult>,
    category_addons: PromisedValue<Vec<AddonShowDetails>>,
    displayed_addons: Vec<AddonShowDetails>,
    /// Indices into `displayed_addons` after the text filter, recomputed only
    /// when the search text or sort changes.
    matching: Vec<usize>,
    matching_key: Option<(String, Sort, bool)>,
    selected_category: i64,
    previous_category: i64,
    sort: Sort,
    prev_sort: Sort,
    ascending: bool,
    prev_ascending: bool,
}

impl Search {
    pub fn new() -> Self {
        Self {
            sort: Sort::TotalDownloads,
            prev_sort: Sort::Id,
            ascending: Sort::TotalDownloads.default_ascending(),
            prev_ascending: Sort::TotalDownloads.default_ascending(),
            ..Default::default()
        }
    }
    fn handle_init(&mut self, service: &AddonService) {
        if !self.is_init {
            self.get_categories
                .set(service.detached(|s| async move { s.get_categories().await }));
            self.is_init = true;
            self.selected_category = 0;
            self.previous_category = 0;
            self.get_addons(service);
        }
    }

    fn poll(&mut self, service: &AddonService) {
        self.get_categories
            .poll_recording(service, "Loading categories");
        if self.get_categories.is_ready() {
            self.get_categories.handle();
            self.categories.clear();
            if let Some(categories) = self.get_categories.value.as_ref() {
                for category in categories.iter() {
                    self.categories.insert(category.id, category.to_owned());
                }
            }
        }

        self.category_addons
            .poll_recording(service, "Loading category addons");
        if self.category_addons.is_ready() {
            self.category_addons.handle();
            self.sort_addons();
        }
    }

    fn get_addons(&mut self, service: &AddonService) {
        let category = self.selected_category;
        self.category_addons
            .set(service.detached(|s| async move { s.get_addons_by_category(category).await }));
    }

    fn get_cagetory_title(&self, category_id: i64) -> String {
        self.categories
            .get(&category_id)
            .map(|category| category.title.to_owned())
            .unwrap_or_else(|| "All".to_string())
    }

    fn handle_sort(&mut self) {
        if self.prev_sort != self.sort {
            self.ascending = self.sort.default_ascending();
        } else if self.prev_ascending == self.ascending {
            return;
        }
        self.prev_sort = self.sort;
        self.prev_ascending = self.ascending;
        self.sort_addons();
    }

    fn sort_addons(&mut self) {
        if let Some(addons) = self.category_addons.value.as_ref() {
            self.displayed_addons = addons.to_vec();
        }
        info!("Sorting addons");
        crate::views::ui_helpers::sort_addons(
            &mut self.displayed_addons,
            self.sort,
            self.ascending,
        );
        self.matching_key = None;
    }

    /// Recompute the filtered row indices only when the filter or sort changed.
    fn ensure_matching(&mut self) {
        let key = (self.search.clone(), self.sort, self.ascending);
        if self.matching_key.as_ref() == Some(&key) {
            return;
        }
        let needle = self.search.to_lowercase();
        self.matching = self
            .displayed_addons
            .iter()
            .enumerate()
            .filter(|(_, addon)| needle.is_empty() || addon.name.to_lowercase().contains(&needle))
            .map(|(index, _)| index)
            .collect();
        self.matching_key = Some(key);
    }
}
impl View for Search {
    fn ui(
        &mut self,
        _ctx: &egui::Context,
        ui: &mut egui::Ui,
        service: &mut AddonService,
    ) -> AddonResponse {
        let mut response = AddonResponse::default();
        self.handle_init(service);
        self.poll(service);

        if self.get_categories.is_polling() {
            ui.spinner();
            return response;
        }

        egui::Panel::top("search_top").show(ui, |ui| {
            self.handle_sort();
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("search_category")
                    .selected_text(self.get_cagetory_title(self.selected_category))
                    .show_ui(ui, |ui| {
                        ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                        if let Some(categories) = self.get_categories.value.as_ref() {
                            for category in categories {
                                ui.selectable_value(
                                    &mut self.selected_category,
                                    category.id,
                                    category.title.to_string(),
                                );
                            }
                        }
                    });
                if self.get_categories.value.is_none() {
                    ui.label(
                        egui::RichText::new("Failed to load addon categories.")
                            .color(egui::Color32::RED),
                    );
                }
                egui::ComboBox::from_id_salt("search_sort")
                    .selected_text(format!("Sort By: {}", self.sort.to_string().to_uppercase()))
                    .show_ui(ui, |ui| {
                        ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                        ui.set_min_width(60.0);
                        for sort in Sort::iter() {
                            ui.selectable_value(&mut self.sort, sort, sort.to_string());
                        }
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        // .desired_width(120.0)
                        .hint_text("Search ..."),
                );
                if !self.search.is_empty() && ui.button("🗙").clicked() {
                    self.search.clear();
                }
            });
            ui.add_space(5.0);
        });

        if self.selected_category != self.previous_category {
            self.get_addons(service);
            self.previous_category = self.selected_category;
        }

        self.ensure_matching();

        egui::CentralPanel::default().show(ui, |ui| {
            if self.category_addons.is_polling() {
                ui.spinner();
                return;
            }
            response = AddonTable::new(&self.displayed_addons, &self.matching)
                .installable(true)
                .ui(ui, &mut self.sort, &mut self.ascending);
        });
        response
    }
}
impl ResetView for Search {
    fn reset(&mut self, service: &mut AddonService) {
        if self.is_init {
            self.get_addons(service);
        }
    }
}
