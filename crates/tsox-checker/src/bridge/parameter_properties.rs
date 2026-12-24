use oxc_ast::ast::{FormalParameters, Program};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use crate::diagnostic_messages::messages;

use super::context::CheckContext;

// Problem: `function f(public x) {}` and a method `m(private x)` declare a parameter property,
// which only a constructor with a body can; tsox said nothing (TS2369).
// Picked: every parameter carrying `public`, `private`, `protected`, `readonly` or `override`
// is reported unless its function is a class constructor that has a body. Constructor
// overloads and an `abstract` or ambient constructor have no body and are reported too, as in
// tsc.
pub fn report_parameter_properties<'ast>(
    program: &'ast Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let mut walker = Walker {
        ctx,
        constructor_with_body: false,
    };
    walker.visit_program(program);
}

struct Walker<'c, 'ast, 'src> {
    ctx: &'c mut CheckContext<'ast, 'src>,
    // Set while visiting the parameters of the function being walked: whether it is a
    // constructor implementation.
    constructor_with_body: bool,
}

impl<'ast> Visit<'ast> for Walker<'_, 'ast, '_> {
    fn visit_method_definition(&mut self, method: &oxc_ast::ast::MethodDefinition<'ast>) {
        let is_constructor = matches!(method.kind, oxc_ast::ast::MethodDefinitionKind::Constructor);
        let saved = self.constructor_with_body;
        self.constructor_with_body = is_constructor && method.value.body.is_some();
        walk::walk_method_definition(self, method);
        self.constructor_with_body = saved;
    }

    fn visit_formal_parameters(&mut self, params: &FormalParameters<'ast>) {
        // Only the immediate `FormalParameters` of a constructor with a body may carry
        // parameter properties; consuming the flag ensures nested functions/arrows/signatures
        // inside parameter defaults or the constructor body are still checked.
        let allowed = std::mem::replace(&mut self.constructor_with_body, false);
        if !allowed {
            for parameter in &params.items {
                let is_property =
                    parameter.accessibility.is_some() || parameter.readonly || parameter.r#override;
                if is_property {
                    self.ctx.error(
                        messages::parameter_property_outside_constructor(),
                        parameter.span(),
                    );
                }
            }
        }
        walk::walk_formal_parameters(self, params);
    }
}

#[cfg(test)]
mod tests {
    use crate::arena::TypeArena;
    use crate::bridge::check_program_with_state;
    use crate::diagnostic_codes::DiagnosticCode;
    use crate::types::FileId;

    #[test]
    fn reports_parameter_properties_in_arrows_and_signatures() {
        let source = r#"
const f = (public x: number) => x;
type Fn = (private y: string) => void;
interface I {
    new (readonly z: boolean): object;
}
class C {
    constructor(public ok: number) {}
}
"#;
        let mut arena = TypeArena::new();
        let (diags, _) =
            check_program_with_state(source, "test.ts", FileId::new(0), &mut arena).unwrap();
        let ts2369_count = diags
            .iter()
            .filter(|d| d.code == DiagnosticCode::ParameterPropertyOutsideConstructor)
            .count();
        assert_eq!(ts2369_count, 3);
    }
}
