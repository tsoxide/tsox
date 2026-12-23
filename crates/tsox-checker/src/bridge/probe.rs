//! Asking one unit what type is at an offset.
//!
//! A unit's types live in its arena and are gone when it ends, so a type cannot be asked of
//! a finished check. A [`ProbeRequest`] rides along with a check instead: while the unit's
//! bodies are walked, each expression that holds the offset offers its type, and the
//! innermost one is kept, already written out as text. A name at its declaration (`x` in
//! `const x = 1`, a parameter, a function) is not an expression; its type is read from the
//! unit's table of symbol types when the walk is done.
//!
//! Nothing here changes what a check finds. A unit with no request does none of this.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use oxc_ast::AstKind;
use oxc_semantic::Semantic;
use oxc_span::Span;

use crate::arena::{TypeArena, TypeId};
use crate::symbol_map::SymbolTypeMap;
use crate::type_display::display_type;
use crate::types::Type;

/// The type as text, or no text for the checker's own "error" type. That one is what an
/// expression gets when the checker could not type it (it has reported or chosen not to
/// report why); it is not a type a person wrote or would want to read.
pub(crate) fn text_of(arena: &TypeArena, type_id: TypeId) -> String {
    match arena.get(type_id) {
        Type::Error => String::new(),
        _ => display_type(arena, type_id),
    }
}

/// The type of the innermost thing that holds an offset, and where that thing is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeAtOffset {
    pub start: u32,
    pub end: u32,
    pub text: String,
}

/// Every typed thing of one file, so a later question about any offset needs no check.
#[derive(Debug, Default)]
pub struct TypeTable {
    // In the order the check offered them: of two spans of one length the first answers, as
    // it does for a single offset.
    entries: Vec<(u32, u32, Arc<str>)>,
    spans: HashSet<(u32, u32)>,
    texts: HashSet<Arc<str>>,
}

impl TypeTable {
    /// What a [`ProbeRequest`] for `offset` would have answered.
    pub fn at(&self, offset: u32) -> Option<TypeAtOffset> {
        let mut best: Option<&(u32, u32, Arc<str>)> = None;
        for entry in &self.entries {
            if entry.0 <= offset
                && offset <= entry.1
                && best.is_none_or(|best| entry.1 - entry.0 < best.1 - best.0)
            {
                best = Some(entry);
            }
        }
        best.filter(|entry| !entry.2.is_empty())
            .map(|(start, end, text)| TypeAtOffset {
                start: *start,
                end: *end,
                text: text.to_string(),
            })
    }

    /// An estimate of what the table takes: its entries and each distinct text once.
    pub fn bytes(&self) -> u64 {
        let entries = self.entries.len()
            * (std::mem::size_of::<(u32, u32, Arc<str>)>() + std::mem::size_of::<(u32, u32)>());
        let texts: usize = self.texts.iter().map(|text| text.len()).sum();
        (entries + texts) as u64
    }

    fn add(&mut self, span: Span, text: String) {
        if !self.spans.insert((span.start, span.end)) {
            return;
        }
        let text = match self.texts.get(text.as_str()) {
            Some(held) => Arc::clone(held),
            None => {
                let text: Arc<str> = text.into();
                self.texts.insert(Arc::clone(&text));
                text
            }
        };
        self.entries.push((span.start, span.end, text));
    }
}

/// A question for one unit: what is the type at `offset`, or, for a table, at every offset?
/// The answer is left here when the unit has been checked; `None` there means nothing typed
/// holds the offset.
#[derive(Debug)]
pub struct ProbeRequest {
    offset: Option<u32>,
    answer: Mutex<Option<TypeAtOffset>>,
    table: Mutex<Option<TypeTable>>,
}

impl ProbeRequest {
    pub fn new(offset: u32) -> Self {
        Self {
            offset: Some(offset),
            answer: Mutex::new(None),
            table: Mutex::new(None),
        }
    }

    /// Asks for the types of the whole file.
    pub fn whole_file() -> Self {
        Self {
            offset: None,
            answer: Mutex::new(None),
            table: Mutex::new(None),
        }
    }

    /// The table, once a unit has been checked for a [`Self::whole_file`] request.
    pub fn take_table(&self) -> Option<TypeTable> {
        self.table.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// The answer, once the unit has been checked.
    pub fn take(&self) -> Option<TypeAtOffset> {
        self.answer.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(crate) fn answer(&self, found: Option<TypeAtOffset>) {
        *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = found;
    }
}

/// What a check keeps while a request is open.
pub enum ProbeState {
    Offset {
        offset: u32,
        best: Option<TypeAtOffset>,
    },
    Table(TypeTable),
}

impl ProbeState {
    pub(crate) fn new(request: &ProbeRequest) -> Self {
        match request.offset {
            Some(offset) => Self::Offset { offset, best: None },
            None => Self::Table(TypeTable::default()),
        }
    }

    /// Whether a thing with this span would be kept. For one offset: it holds the offset and
    /// is smaller than what is kept. The inner expressions are typed before the outer ones,
    /// so of two spans that are the same the first stays.
    pub(crate) fn wants(&self, span: Span) -> bool {
        match self {
            Self::Offset { offset, best } => {
                span.start <= *offset
                    && *offset <= span.end
                    && best
                        .as_ref()
                        .is_none_or(|best| span.end - span.start < best.end - best.start)
            }
            Self::Table(table) => !table.spans.contains(&(span.start, span.end)),
        }
    }

    pub(crate) fn offer(&mut self, span: Span, text: String) {
        if !self.wants(span) {
            return;
        }
        match self {
            Self::Offset { best, .. } => {
                *best = Some(TypeAtOffset {
                    start: span.start,
                    end: span.end,
                    text,
                });
            }
            Self::Table(table) => table.add(span, text),
        }
    }

    /// Adds the names at their declarations, which are not expressions, and leaves the answer
    /// in the request. A thing the checker could not type is kept while checking, with no
    /// text, so that a larger expression around it does not stand in for it; it is not an
    /// answer.
    pub(crate) fn finish(
        mut self,
        request: &ProbeRequest,
        semantic: &Semantic<'_>,
        symbols: &SymbolTypeMap,
        arena: &TypeArena,
    ) {
        match &self {
            Self::Offset { offset, .. } => {
                if let Some((span, text)) = declared_name(semantic, symbols, arena, *offset) {
                    self.offer(span, text);
                }
            }
            Self::Table(_) => {
                for node in semantic.nodes().iter() {
                    let AstKind::BindingIdentifier(binding) = node.kind() else {
                        continue;
                    };
                    if self.wants(binding.span)
                        && let Some(symbol) = binding.symbol_id.get()
                        && let Some(type_id) = symbols.get(symbol)
                    {
                        self.offer(binding.span, text_of(arena, type_id));
                    }
                }
            }
        }
        match self {
            Self::Offset { best, .. } => {
                request.answer(best.filter(|best| !best.text.is_empty()));
            }
            Self::Table(table) => {
                *request.table.lock().unwrap_or_else(|e| e.into_inner()) = Some(table);
            }
        }
    }
}

/// Offers the type of a thing at `span` to the open request, if there is one and the thing
/// holds its offset. The places that type a name or a member themselves, without going through
/// the expression typer (a callee), call this so the request still sees them.
pub(crate) fn offer(ctx: &mut super::context::CheckContext<'_, '_>, span: Span, type_id: TypeId) {
    if ctx.probe.as_ref().is_some_and(|probe| probe.wants(span)) {
        let text = text_of(&ctx.arena, type_id);
        if let Some(probe) = ctx.probe.as_mut() {
            probe.offer(span, text);
        }
    }
}

/// The name at its declaration that holds the offset, with the type the unit gave its symbol.
fn declared_name(
    semantic: &Semantic<'_>,
    symbols: &SymbolTypeMap,
    arena: &TypeArena,
    offset: u32,
) -> Option<(Span, String)> {
    let mut best: Option<(Span, String)> = None;
    for node in semantic.nodes().iter() {
        let AstKind::BindingIdentifier(binding) = node.kind() else {
            continue;
        };
        let span = binding.span;
        if span.start > offset || offset > span.end {
            continue;
        }
        if best
            .as_ref()
            .is_some_and(|(kept, _)| kept.end - kept.start <= span.end - span.start)
        {
            continue;
        }
        let Some(symbol) = binding.symbol_id.get() else {
            continue;
        };
        let Some(type_id) = symbols.get(symbol) else {
            continue;
        };
        best = Some((span, text_of(arena, type_id)));
    }
    best
}

#[cfg(test)]
mod tests {
    use super::ProbeRequest;
    use crate::arena::TypeArena;
    use crate::bridge::{FileEnv, check_file};
    use crate::types::FileId;

    const SOURCE: &str = r#"
interface Box<T> { value: T; map<U>(f: (x: T) => U): Box<U> }
declare const box: Box<number>;
const s = box.map(n => String(n)).map(t => ({ t, len: t.length }));
function pick(x: string | number) {
    if (typeof x === "string") { return x.toUpperCase(); }
    return x.toFixed(2);
}
class C { #n = 1; get n() { return this.#n; } m([a, b]: [number, boolean]) { return b ? a : this.n; } }
let loose; loose = [new C(), pick(1)] as const;
for (const item of [1, 2]) { item satisfies number; missing(item); }
"#;

    fn run(request: &ProbeRequest) {
        let mut arena = TypeArena::default();
        let env = FileEnv {
            probe: Some(request),
            ..FileEnv::default()
        };
        check_file(SOURCE, "a.ts", FileId::new(0), &mut arena, env).unwrap();
    }

    #[test]
    fn a_table_answers_every_offset_as_a_check_for_that_offset_does() {
        let whole = ProbeRequest::whole_file();
        run(&whole);
        let table = whole.take_table().unwrap();
        for offset in 0..=SOURCE.len() as u32 {
            let one = ProbeRequest::new(offset);
            run(&one);
            assert_eq!(table.at(offset), one.take(), "offset {offset}");
        }
    }
}
