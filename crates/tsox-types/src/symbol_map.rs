use oxc_semantic::SymbolId;

use crate::arena::TypeId;

#[inline]
fn symbol_index(symbol_id: SymbolId) -> usize {
    symbol_id.index()
}

// oxc's semantic analysis assigns every binding a dense, small SymbolId, so a plain
// Vec indexed by that id is an O(1) array lookup instead of a hash map, at the cost
// of the occasional resize in declare() below when a new, larger id shows up.
pub struct SymbolTypeMap {
    types: Vec<Option<TypeId>>,
    // What the open trials replaced, newest last. Nothing is noted outside a trial.
    journal: Vec<(usize, Option<TypeId>)>,
    trials: u32,
}

impl SymbolTypeMap {
    pub fn new() -> Self {
        Self {
            types: Vec::new(),
            journal: Vec::new(),
            trials: 0,
        }
    }

    pub fn declare(&mut self, symbol_id: SymbolId, type_id: TypeId) {
        let index = symbol_index(symbol_id);
        if index >= self.types.len() {
            self.types.resize(index + 1, None);
        }
        if self.trials > 0 {
            self.journal.push((index, self.types[index]));
        }
        self.types[index] = Some(type_id);
    }

    /// Starts a trial; give the mark to `roll_back`.
    pub fn begin_trial(&mut self) -> usize {
        self.trials += 1;
        self.journal.len()
    }

    /// Undoes what was declared since the trial that gave this mark began.
    pub fn roll_back(&mut self, mark: usize) {
        while self.journal.len() > mark {
            if let Some((index, held)) = self.journal.pop() {
                self.types[index] = held;
            }
        }
        self.trials -= 1;
    }

    /// Ends a trial and keeps what it declared.
    pub fn commit_trial(&mut self, mark: usize) {
        self.trials -= 1;
        if self.trials == 0 {
            self.journal.truncate(mark);
        }
    }

    pub fn declared_since(&self, mark: usize) -> bool {
        self.journal.len() > mark
    }

    /// Declarations made until `resume_trials` are kept whatever trial is open.
    pub fn suspend_trials(&mut self) -> u32 {
        std::mem::take(&mut self.trials)
    }

    pub fn resume_trials(&mut self, trials: u32) {
        self.trials = trials;
    }

    pub fn get(&self, symbol_id: SymbolId) -> Option<TypeId> {
        self.types.get(symbol_index(symbol_id)).copied().flatten()
    }

    #[allow(dead_code)]
    pub fn is_declared(&self, symbol_id: SymbolId) -> bool {
        self.types
            .get(symbol_index(symbol_id))
            .is_some_and(Option::is_some)
    }
}

impl Default for SymbolTypeMap {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::SymbolId;
    use super::SymbolTypeMap;
    use crate::arena::TypeArena;

    #[test]
    fn a_trial_undoes_what_it_declared_and_keeps_what_was_settled() {
        let arena = TypeArena::default();
        let (one, two) = (arena.number(), arena.string());
        let (a, b, c) = (SymbolId::new(0), SymbolId::new(1), SymbolId::new(2));
        let mut map = SymbolTypeMap::new();
        map.declare(a, one);
        let outer = map.begin_trial();
        map.declare(a, two);
        let inner = map.begin_trial();
        map.declare(b, two);
        let suspended = map.suspend_trials();
        map.declare(c, two);
        map.resume_trials(suspended);
        map.roll_back(inner);
        assert_eq!(map.get(a), Some(two));
        assert_eq!(map.get(b), None);
        map.roll_back(outer);
        assert_eq!(map.get(a), Some(one));
        assert_eq!(map.get(c), Some(two));
    }
}
