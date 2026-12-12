//! The list both Modrinth tabs browse.
//!
//! The mod tab and the modpack tab are the same thing over a different subject:
//! a search result list, a highlighted row, and the versions of that row's
//! project. The fields and the selection rules live here once; what stays in
//! [`mods`](super::mods) and [`modpacks`](super::modpacks) is the request each
//! one sends and the events it answers.

use crate::modrinth::{SearchHit, Version};

/// One project list plus the versions of the highlighted project.
#[derive(Debug, Clone, Default)]
pub struct ModrinthList {
    /// Search results, in display order.
    pub hits: Vec<SearchHit>,
    /// Index of the highlighted result.
    pub selected: usize,
    /// Versions of the highlighted project.
    pub versions: Vec<Version>,
    /// Index of the highlighted version.
    pub version_pick: usize,
    /// The project the version list belongs to.
    pub versions_for: Option<String>,
    /// A version request is in flight.
    pub loading_versions: bool,
    /// A search is in flight.
    pub searching: bool,
    /// What the search field holds.
    pub query: String,
    /// Why the last request failed.
    pub error: Option<String>,
}

impl ModrinthList {
    /// The highlighted result.
    pub fn selected_hit(&self) -> Option<&SearchHit> {
        self.hits.get(self.selected)
    }

    /// The highlighted version.
    pub fn selected_version(&self) -> Option<&Version> {
        self.versions.get(self.version_pick)
    }

    /// Highlight result `index` and report the project whose versions are now
    /// needed. `None` means the index went stale before the click arrived.
    pub(crate) fn select_hit(&mut self, index: usize) -> Option<String> {
        let hit = self.hits.get(index)?;
        self.selected = index;
        Some(hit.project_id.clone())
    }

    /// Highlight version `index`, ignoring one that is no longer in the list.
    pub(crate) fn select_version(&mut self, index: usize) {
        if index < self.versions.len() {
            self.version_pick = index;
        }
    }

    /// Start a search: mark it in flight and drop what the last one listed.
    pub(crate) fn begin_search(&mut self) {
        self.searching = true;
        self.error = None;
        self.versions.clear();
        self.versions_for = None;
        self.version_pick = 0;
    }

    /// Replace the results with a finished search and highlight the first row.
    pub(crate) fn finish_search(&mut self, hits: Vec<SearchHit>) {
        self.searching = false;
        self.hits = hits;
        self.selected = 0;
        self.error = None;
        if self.hits.is_empty() {
            self.versions.clear();
            self.versions_for = None;
        }
    }

    /// A search that failed; the message is what the card shows.
    pub(crate) fn fail_search(&mut self, message: String) {
        self.searching = false;
        self.error = Some(message);
    }

    /// Replace the version list and pick the version Modrinth marks default.
    pub(crate) fn finish_versions(&mut self, versions: Vec<Version>) {
        self.loading_versions = false;
        self.error = None;
        self.version_pick = Version::default_pick(&versions).unwrap_or(0);
        self.versions = versions;
    }

    /// A version request that failed.
    pub(crate) fn fail_versions(&mut self, message: String) {
        self.loading_versions = false;
        self.error = Some(message);
    }

    /// Forget the previous target's results, keeping the typed query.
    pub(crate) fn reset(&mut self) {
        self.searching = false;
        self.loading_versions = false;
        self.hits.clear();
        self.versions.clear();
        self.versions_for = None;
        self.selected = 0;
        self.version_pick = 0;
    }

    /// Begin loading `project_id`'s versions.
    ///
    /// Returns `false` when the same project's list is already on its way, so a
    /// repeated click does not queue a second request.
    pub(crate) fn begin_versions(&mut self, project_id: &str) -> bool {
        if self.loading_versions && self.versions_for.as_deref() == Some(project_id) {
            return false;
        }
        self.versions.clear();
        self.version_pick = 0;
        self.versions_for = Some(project_id.to_string());
        self.loading_versions = true;
        self.error = None;
        true
    }
}
