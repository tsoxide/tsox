use std::collections::HashMap;

use oxc_ast::ast::{
    Class, ClassElement, MethodDefinitionKind, Program, PropertyKey, TSInterfaceDeclaration,
    TSSignature, TSTypeLiteral, TSTypeParameterDeclaration,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};

use crate::diagnostic_messages::messages;

use super::context::CheckContext;

// Problem: two members of one class, interface or type literal with the same name
// (`a(): number; a: number;`, `"a b": number; "a b": number;`, `1: number; 1.0: number;`) and a
// type parameter list that names one parameter twice (`class C<T, T>`) went unreported
// (TS2300).
// Picked: the rules read off tsc's own output. In a class, a property after a member of its name
// is reported at the property; a method after a property is reported at both, and two methods
// are overloads. In an interface or type literal every member of a clashing name is reported,
// two methods again being overloads. A repeated type parameter is reported at each occurrence.
// Names compare as the property they make (`1`, `1.0` and `"1"` are one name). A class names the
// member as it was written, the others by the property name.
// Cost: accessors are not compared, and neither are members of separate declarations of one
// merged interface.
pub fn report_duplicate_members<'ast>(
    program: &'ast Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let mut walker = Walker { ctx };
    walker.visit_program(program);
}

struct Walker<'c, 'ast, 'src> {
    ctx: &'c mut CheckContext<'ast, 'src>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Property,
    Method,
}

fn canonical_name(key: &PropertyKey<'_>) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => Some(s.value.to_string()),
        PropertyKey::NumericLiteral(n) => Some(number_name(n.value)),
        _ => None,
    }
}

// The property name a number literal makes: `1.0` and `1.` are `1`.
fn number_name(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{}", value as i128)
    } else {
        format!("{value}")
    }
}

impl Walker<'_, '_, '_> {
    fn text(&self, span: Span) -> String {
        self.ctx
            .source_text
            .get(span.start as usize..span.end as usize)
            .unwrap_or_default()
            .to_string()
    }

    fn report(&mut self, text: &str, span: Span) {
        self.ctx
            .error(messages::duplicate_type_declaration(text), span);
    }

    // Two passes, both read off tsc. The binder (bindPropertyOrMethodOrAccessor) merges the
    // declarations of one name and reports every declaration of a symbol when a new one conflicts
    // with what it already holds (a getter after a property, a method after a getter). The checker
    // (checkClassForDuplicateDeclarations) then reports a member at its own name when it clashes
    // with an earlier member of the name, and two methods are overloads, not clashes.
    fn check_class(&mut self, class: &Class<'_>) {
        // Symbol flags as the binder numbers them, and what each kind may not share a symbol with.
        const PROPERTY: u32 = 4;
        const METHOD: u32 = 8192;
        const GET: u32 = 32768;
        const SET: u32 = 65536;
        fn excludes(flags: u32) -> u32 {
            match flags {
                PROPERTY => 0,
                METHOD => 103359,
                GET => 46015,
                SET => 78783,
                _ => 0,
            }
        }
        // Meanings as the checker numbers them.
        const C_GET: u32 = 1;
        const C_SET: u32 = 2;
        const C_PROPERTY: u32 = 3;
        const C_METHOD: u32 = 8;

        struct Entry {
            written: String,
            name: String,
            is_static: bool,
            span: Span,
            symbol_flag: u32,
            meaning: u32,
        }
        let mut entries: Vec<Entry> = Vec::new();
        for element in &class.body.body {
            let (key, is_static, symbol_flag, meaning) = match element {
                ClassElement::PropertyDefinition(p) => (&p.key, p.r#static, PROPERTY, C_PROPERTY),
                ClassElement::MethodDefinition(m) => match m.kind {
                    MethodDefinitionKind::Method => (&m.key, m.r#static, METHOD, C_METHOD),
                    MethodDefinitionKind::Get => (&m.key, m.r#static, GET, C_GET),
                    MethodDefinitionKind::Set => (&m.key, m.r#static, SET, C_SET),
                    _ => continue,
                },
                _ => continue,
            };
            let Some(name) = canonical_name(key) else {
                continue;
            };
            let span = key.span();
            entries.push(Entry {
                written: self.text(span),
                name,
                is_static,
                span,
                symbol_flag,
                meaning,
            });
        }

        // Binder: per (name, static), a new declaration whose flags exclude what the symbol already
        // holds makes every declaration of that symbol clash.
        let mut symbols: std::collections::HashMap<(String, bool), (u32, Vec<usize>)> =
            std::collections::HashMap::new();
        let mut clashing: Vec<bool> = vec![false; entries.len()];
        for (index, entry) in entries.iter().enumerate() {
            let symbol = symbols
                .entry((entry.name.clone(), entry.is_static))
                .or_insert((0, Vec::new()));
            if symbol.0 & excludes(entry.symbol_flag) != 0 {
                for &earlier in &symbol.1 {
                    clashing[earlier] = true;
                }
                clashing[index] = true;
            }
            symbol.0 |= entry.symbol_flag;
            symbol.1.push(index);
        }

        // Checker: a member clashing with an earlier meaning of its name is reported at its own
        // name. Two methods are overloads; a method and a non-method clash.
        let mut names: std::collections::HashMap<(String, bool), u32> =
            std::collections::HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            let key = (entry.name.clone(), entry.is_static);
            match names.get(&key).copied() {
                None => {
                    names.insert(key, entry.meaning);
                }
                Some(prev) => {
                    let prev_is_method = prev & C_METHOD != 0;
                    let is_method = entry.meaning & C_METHOD != 0;
                    if prev_is_method || is_method {
                        if prev_is_method != is_method {
                            clashing[index] = true;
                        }
                    } else if prev & entry.meaning != 0 {
                        clashing[index] = true;
                    } else {
                        names.insert(key, prev | entry.meaning);
                    }
                }
            }
        }

        for (index, entry) in entries.iter().enumerate() {
            if clashing[index] {
                self.report(&entry.written, entry.span);
            }
        }
    }

    // The members of an interface or a type literal: every one of a clashing name is reported.
    fn check_signatures(&mut self, members: &[TSSignature<'_>]) {
        let mut by_name: HashMap<String, Vec<(Kind, Span)>> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for member in members {
            let (key, kind) = match member {
                TSSignature::TSPropertySignature(p) => (&p.key, Kind::Property),
                TSSignature::TSMethodSignature(m)
                    if matches!(m.kind, oxc_ast::ast::TSMethodSignatureKind::Method) =>
                {
                    (&m.key, Kind::Method)
                }
                _ => continue,
            };
            let Some(name) = canonical_name(key) else {
                continue;
            };
            if !by_name.contains_key(&name) {
                order.push(name.clone());
            }
            by_name.entry(name).or_default().push((kind, key.span()));
        }
        for name in order {
            let group = &by_name[&name];
            let clash = group.len() > 1 && group.iter().any(|(kind, _)| *kind == Kind::Property);
            if clash {
                for &(_, span) in group {
                    self.report(&name, span);
                }
            }
        }
    }

    fn check_type_parameters(&mut self, list: &TSTypeParameterDeclaration<'_>) {
        for (index, parameter) in list.params.iter().enumerate() {
            let name = parameter.name.name.as_str();
            // Only the later ones: the first is the declaration.
            let repeated = list.params[..index]
                .iter()
                .any(|earlier| earlier.name.name == name);
            if repeated {
                self.report(name, parameter.name.span);
            }
        }
    }
}

impl<'ast> Visit<'ast> for Walker<'_, 'ast, '_> {
    fn visit_class(&mut self, class: &Class<'ast>) {
        self.check_class(class);
        walk::walk_class(self, class);
    }

    fn visit_ts_interface_declaration(&mut self, decl: &TSInterfaceDeclaration<'ast>) {
        self.check_signatures(&decl.body.body);
        walk::walk_ts_interface_declaration(self, decl);
    }

    fn visit_ts_type_literal(&mut self, literal: &TSTypeLiteral<'ast>) {
        self.check_signatures(&literal.members);
        walk::walk_ts_type_literal(self, literal);
    }

    fn visit_ts_type_parameter_declaration(&mut self, list: &TSTypeParameterDeclaration<'ast>) {
        self.check_type_parameters(list);
        walk::walk_ts_type_parameter_declaration(self, list);
    }
}
