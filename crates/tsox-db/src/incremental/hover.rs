//! The types of files someone has asked about, kept from their last check.
//!
//! A unit's types are gone when its check ends, so a question about a type used to check the
//! file again. A file that was asked about once is now watched: every later check of its
//! unit records the types of the whole file on the way, and a question is answered from that
//! record without a check. A record belongs to the unit output and the text it was made
//! with, and is not used for any other.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use tsox_checker::bridge::{ProbeRequest, TypeTable};

use super::project::SccOutput;
use crate::types::FileId;

// A record holds every typed thing of its file, so only the files asked about last are kept.
const WATCHED_FILES: usize = 8;

struct Held {
    output: Weak<SccOutput>,
    text: u128,
    table: Arc<TypeTable>,
}

/// Keyed by the hash of a file's path, which a graph rebuild does not change.
#[derive(Default)]
pub struct Hover {
    // Least recently asked about first.
    files: Mutex<Vec<(u64, Option<Held>)>>,
}

impl Hover {
    fn files(&self) -> std::sync::MutexGuard<'_, Vec<(u64, Option<Held>)>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks a file as asked about.
    pub(super) fn watch(&self, key: u64) {
        let mut files = self.files();
        let entry = match files.iter().position(|(held, _)| *held == key) {
            Some(at) => files.remove(at),
            None => (key, None),
        };
        files.push(entry);
        if files.len() > WATCHED_FILES {
            files.remove(0);
        }
    }

    /// The requests a check of a unit carries: one for each member being watched.
    pub(super) fn requests(&self, members: &HashMap<u64, FileId>) -> Vec<(FileId, ProbeRequest)> {
        self.files()
            .iter()
            .filter_map(|(key, _)| members.get(key))
            .map(|id| (*id, ProbeRequest::whole_file()))
            .collect()
    }

    pub(super) fn keep(
        &self,
        key: u64,
        output: &Arc<SccOutput>,
        text: u128,
        table: Arc<TypeTable>,
    ) {
        if let Some((_, held)) = self.files().iter_mut().find(|(held, _)| *held == key) {
            *held = Some(Held {
                output: Arc::downgrade(output),
                text,
                table,
            });
        }
    }

    /// An estimate of what the records take.
    pub(super) fn bytes(&self) -> u64 {
        self.files()
            .iter()
            .filter_map(|(_, held)| held.as_ref())
            .map(|held| held.table.bytes())
            .sum()
    }

    /// The record of a file, if it was made with this output and this text.
    pub(super) fn table(
        &self,
        key: u64,
        output: &Arc<SccOutput>,
        text: u128,
    ) -> Option<Arc<TypeTable>> {
        self.files()
            .iter()
            .find(|(held, _)| *held == key)
            .and_then(|(_, held)| held.as_ref())
            .filter(|held| held.text == text && Weak::ptr_eq(&held.output, &Arc::downgrade(output)))
            .map(|held| Arc::clone(&held.table))
    }
}
