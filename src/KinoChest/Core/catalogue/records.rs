//! What a save or an export writes: the visible, hidden and missing videos together.
use crate::Core::{
    catalogue::{self, CatalogUpdate},
    models::{AxonCatalogRecord, AxonDirectoryCatalog},
    parallel,
};
use std::{collections::BTreeMap, sync::Arc};

/// The catalogue and its exports include hidden and missing files, but
/// never the UI's derived series index. Workers only borrow these three maps.
pub(crate) struct SaveRecords<'a> {
    pub(crate) catalog: &'a AxonDirectoryCatalog,
    pub(crate) hidden: &'a BTreeMap<String, AxonCatalogRecord>,
    pub(crate) missing: &'a BTreeMap<String, AxonCatalogRecord>,
}

impl<'a> SaveRecords<'a> {
    pub(crate) fn snapshot(&self) -> AxonDirectoryCatalog {
        let mut entries = self.catalog.entries.clone();
        // Extend directly from the smaller maps, without allocating temporary trees.
        entries.extend(
            self.hidden
                .iter()
                .chain(self.missing)
                .map(|(k, row)| (k.clone(), row.clone())),
        );
        AxonDirectoryCatalog {
            library_root: self.catalog.library_root.clone(),
            root_identity: self.catalog.root_identity.clone(),
            entries,
            ..Default::default()
        }
    }

    /// Check the live records after a background import. Every distinct
    /// snapshot key must still exist, even when a file has changed visibility.
    /// Looking up the snapshot keys also catches an accidental duplicate in
    /// two live maps that masks a different, missing key.
    pub(crate) fn unchanged(&self, previous: &AxonDirectoryCatalog) -> bool {
        if self.catalog.library_root != previous.library_root
            || self.catalog.root_identity != previous.root_identity
            || self.catalog.entries.len() + self.hidden.len() + self.missing.len()
                != previous.entries.len()
        {
            return false;
        }
        let mut visible = self.catalog.entries.iter().peekable();
        let mut hidden = self.hidden.iter().peekable();
        let mut missing = self.missing.iter().peekable();
        let pairs = previous.entries.iter().map(|(key, expected)| {
            let current = visible
                .next_if(|(k, _)| *k == key)
                .or_else(|| hidden.next_if(|(k, _)| *k == key))
                .or_else(|| missing.next_if(|(k, _)| *k == key));
            (current.map(|(_, record)| record), expected)
        });
        !parallel::any(pairs, 128, |(current, expected)| current != Some(expected))
    }

    /// Only the changes since the last full snapshot need a new copy.
    /// Membership, identity or drive changes require a new full snapshot.
    pub(crate) fn edited<'k>(
        &self,
        pending: Option<&CatalogUpdate>,
        keys: impl Iterator<Item = &'k str>,
    ) -> Option<CatalogUpdate> {
        if let Some(old) = pending
            && (old.root_identity != self.catalog.root_identity
                || old.library_root != self.catalog.library_root
                || (old.complete
                    && old.entries.len()
                        != self.catalog.entries.len() + self.hidden.len() + self.missing.len()))
        {
            return None;
        }
        let mut update = pending.cloned().unwrap_or_else(|| CatalogUpdate {
            library_root: self.catalog.library_root.clone(),
            root_identity: self.catalog.root_identity.clone(),
            entries: Arc::default(),
            amendments: None,
            complete: false,
        });
        let base = pending.filter(|p| p.complete).map(|p| &p.entries);
        let changes = if update.complete {
            update.amendments.get_or_insert_with(Arc::default)
        } else {
            &mut update.entries
        };
        parallel::try_project(
            keys,
            128,
            |key| {
                let row = self
                    .catalog
                    .entries
                    .get(key)
                    .or_else(|| self.hidden.get(key))
                    .or_else(|| self.missing.get(key))?;
                if let Some(original) = base {
                    catalogue::check_edit(original.get(key), row).ok()?;
                }
                Some((key.to_owned(), row.clone()))
            },
            |item| {
                let (key, row) = item.ok_or(())?;
                Arc::make_mut(changes).insert(key, row);
                Ok::<(), ()>(())
            },
        )
        .ok()?;
        Some(update)
    }
}
