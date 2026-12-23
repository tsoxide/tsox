//! Collections that can undo what a trial wrote to them.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash, RandomState};
use std::ops::Deref;

use crate::symbol_map::SymbolTypeMap;

/// State a trial may write. `begin` gives a mark; one of `roll_back` or `commit` takes it.
pub(super) trait Trial {
    fn begin(&mut self) -> usize;
    fn roll_back(&mut self, mark: usize);
    fn commit(&mut self, _mark: usize) {}
    fn wrote_since(&self, mark: usize) -> bool;
}

/// A map that logs what each insert replaced while a trial is open. Reads go through
/// `Deref`; there is no `DerefMut`, so it cannot be written past the log.
pub struct TrialMap<K, V, S = RandomState> {
    map: HashMap<K, V, S>,
    log: Vec<(K, Option<V>)>,
    trials: u32,
}

impl<K, V, S: Default> Default for TrialMap<K, V, S> {
    fn default() -> Self {
        Self {
            map: HashMap::default(),
            log: Vec::new(),
            trials: 0,
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone, S: BuildHasher + Default> TrialMap<K, V, S> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if self.trials == 0 {
            return self.map.insert(key, value);
        }
        let held = self.map.insert(key.clone(), value);
        self.log.push((key, held.clone()));
        held
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let held = self.map.remove(key);
        if self.trials > 0 && held.is_some() {
            self.log.push((key.clone(), held.clone()));
        }
        held
    }

    /// The value under `key`, made by `make` if there is none.
    pub fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &V {
        if !self.map.contains_key(&key) {
            self.insert(key.clone(), make());
        }
        &self.map[&key]
    }

    /// The value under `key`, to change in place.
    pub fn get_or_default(&mut self, key: K) -> &mut V
    where
        V: Default,
    {
        if self.trials > 0 {
            self.log.push((key.clone(), self.map.get(&key).cloned()));
        }
        self.map.entry(key).or_default()
    }
}

impl<K, V, S> Deref for TrialMap<K, V, S> {
    type Target = HashMap<K, V, S>;
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl<K: Eq + Hash + Clone, V: Clone, S: BuildHasher + Default> Trial for TrialMap<K, V, S> {
    fn begin(&mut self) -> usize {
        self.trials += 1;
        self.log.len()
    }

    fn roll_back(&mut self, mark: usize) {
        while self.log.len() > mark {
            match self.log.pop() {
                Some((key, Some(held))) => {
                    self.map.insert(key, held);
                }
                Some((key, None)) => {
                    self.map.remove(&key);
                }
                None => {}
            }
        }
        self.trials -= 1;
    }

    fn commit(&mut self, mark: usize) {
        self.trials -= 1;
        if self.trials == 0 {
            self.log.truncate(mark);
        }
    }

    fn wrote_since(&self, mark: usize) -> bool {
        self.log.len() > mark
    }
}

/// `TrialMap` for a set.
pub struct TrialSet<T, S = RandomState> {
    set: HashSet<T, S>,
    log: Vec<(T, bool)>,
    trials: u32,
}

impl<T, S: Default> Default for TrialSet<T, S> {
    fn default() -> Self {
        Self {
            set: HashSet::default(),
            log: Vec::new(),
            trials: 0,
        }
    }
}

impl<T: Eq + Hash + Clone, S: BuildHasher + Default> TrialSet<T, S> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, value: T) -> bool {
        if self.trials == 0 {
            return self.set.insert(value);
        }
        let new = self.set.insert(value.clone());
        if new {
            self.log.push((value, false));
        }
        new
    }

    /// Makes the set hold exactly `values`.
    pub fn replace(&mut self, values: HashSet<T, S>) {
        if self.trials == 0 {
            self.set = values;
            return;
        }
        let gone: Vec<T> = self.set.difference(&values).cloned().collect();
        for value in &gone {
            self.remove(value);
        }
        for value in values {
            self.insert(value);
        }
    }

    pub fn remove(&mut self, value: &T) -> bool {
        let held = self.set.remove(value);
        if self.trials > 0 && held {
            self.log.push((value.clone(), true));
        }
        held
    }
}

impl<T, S> Deref for TrialSet<T, S> {
    type Target = HashSet<T, S>;
    fn deref(&self) -> &Self::Target {
        &self.set
    }
}

impl<T: Eq + Hash + Clone, S: BuildHasher + Default> Trial for TrialSet<T, S> {
    fn begin(&mut self) -> usize {
        self.trials += 1;
        self.log.len()
    }

    fn roll_back(&mut self, mark: usize) {
        while self.log.len() > mark {
            match self.log.pop() {
                Some((value, true)) => {
                    self.set.insert(value);
                }
                Some((value, false)) => {
                    self.set.remove(&value);
                }
                None => {}
            }
        }
        self.trials -= 1;
    }

    fn commit(&mut self, mark: usize) {
        self.trials -= 1;
        if self.trials == 0 {
            self.log.truncate(mark);
        }
    }

    fn wrote_since(&self, mark: usize) -> bool {
        self.log.len() > mark
    }
}

// Appended to and never rewritten, so the length is the mark.
impl<T> Trial for Vec<T> {
    fn begin(&mut self) -> usize {
        self.len()
    }
    fn roll_back(&mut self, mark: usize) {
        self.truncate(mark);
    }
    fn wrote_since(&self, mark: usize) -> bool {
        self.len() > mark
    }
}

impl<T> Trial for Option<Vec<T>> {
    fn begin(&mut self) -> usize {
        self.as_ref().map_or(0, Vec::len)
    }
    fn roll_back(&mut self, mark: usize) {
        if let Some(held) = self {
            held.truncate(mark);
        }
    }
    fn wrote_since(&self, mark: usize) -> bool {
        self.as_ref().map_or(0, Vec::len) > mark
    }
}

impl Trial for bool {
    fn begin(&mut self) -> usize {
        usize::from(*self)
    }
    fn roll_back(&mut self, mark: usize) {
        *self = mark != 0;
    }
    fn wrote_since(&self, mark: usize) -> bool {
        usize::from(*self) != mark
    }
}

impl Trial for SymbolTypeMap {
    fn begin(&mut self) -> usize {
        self.begin_trial()
    }
    fn roll_back(&mut self, mark: usize) {
        SymbolTypeMap::roll_back(self, mark);
    }
    fn commit(&mut self, mark: usize) {
        self.commit_trial(mark);
    }
    fn wrote_since(&self, mark: usize) -> bool {
        self.declared_since(mark)
    }
}

// Built whole by the passes that run before the walk, so there is nothing to log.
impl<K: Eq + Hash, V, S: BuildHasher + Default> From<HashMap<K, V, S>> for TrialMap<K, V, S> {
    fn from(map: HashMap<K, V, S>) -> Self {
        Self {
            map,
            log: Vec::new(),
            trials: 0,
        }
    }
}

impl<K: Eq + Hash, V, S: BuildHasher + Default> FromIterator<(K, V)> for TrialMap<K, V, S> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(items: I) -> Self {
        items.into_iter().collect::<HashMap<K, V, S>>().into()
    }
}

impl<'m, K, V, S> IntoIterator for &'m TrialMap<K, V, S> {
    type Item = (&'m K, &'m V);
    type IntoIter = std::collections::hash_map::Iter<'m, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::{Trial, TrialMap, TrialSet};

    #[test]
    fn nested_trials_undo_to_the_state_each_began_in() {
        let mut map: TrialMap<u32, u32> = TrialMap::new();
        let mut set: TrialSet<u32> = TrialSet::new();
        map.insert(1, 10);
        set.insert(1);
        let (outer_map, outer_set) = (map.begin(), set.begin());
        map.insert(1, 11);
        set.insert(2);
        let (inner_map, inner_set) = (map.begin(), set.begin());
        *map.get_or_default(1) = 12;
        map.insert(2, 20);
        map.remove(&1);
        set.remove(&1);
        set.replace([7].into_iter().collect());
        assert!(map.wrote_since(inner_map) && set.wrote_since(inner_set));
        map.roll_back(inner_map);
        set.roll_back(inner_set);
        assert_eq!((map.get(&1), map.get(&2)), (Some(&11), None));
        assert!(set.contains(&1) && set.contains(&2) && set.len() == 2);
        map.roll_back(outer_map);
        set.roll_back(outer_set);
        assert_eq!(map.get(&1), Some(&10));
        assert!(set.contains(&1) && set.len() == 1);
    }

    #[test]
    fn a_committed_trial_is_still_undone_by_the_one_around_it() {
        let mut map: TrialMap<u32, u32> = TrialMap::new();
        let outer = map.begin();
        let inner = map.begin();
        map.insert(1, 1);
        map.commit(inner);
        assert_eq!(map.get(&1), Some(&1));
        map.roll_back(outer);
        assert_eq!(map.get(&1), None);
    }
}
