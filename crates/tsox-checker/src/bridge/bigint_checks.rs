use oxc_ast::ast::{
    MethodDefinition, Program, PropertyDefinition, PropertyKey, TSMethodSignature,
    TSPropertySignature,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use crate::diagnostic_messages::messages;

use super::context::CheckContext;

// BigInt property names are invalid in declarations as well as object literals. The
// expression bridge owns object literals; this syntax pass covers class, interface and
// type-literal members, which are resolved before bodies and otherwise disappear when
// the type resolver declines to represent their key.
pub fn report_bigint_property_names<'ast>(
    program: &Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    Walker { ctx }.visit_program(program);
}

struct Walker<'c, 'ast, 'src> {
    ctx: &'c mut CheckContext<'ast, 'src>,
}

impl Walker<'_, '_, '_> {
    fn report_bigint_key(&mut self, key: &PropertyKey<'_>, computed: bool) {
        if matches!(key, PropertyKey::BigIntLiteral(_)) {
            let message = if computed {
                messages::computed_property_name_type_invalid()
            } else {
                messages::bigint_property_name_invalid()
            };
            self.ctx.error(message, key.span());
        }
    }
}

impl<'ast> Visit<'ast> for Walker<'_, 'ast, '_> {
    fn visit_property_definition(&mut self, property: &PropertyDefinition<'ast>) {
        self.report_bigint_key(&property.key, property.computed);
        walk::walk_property_definition(self, property);
    }

    fn visit_method_definition(&mut self, method: &MethodDefinition<'ast>) {
        self.report_bigint_key(&method.key, method.computed);
        walk::walk_method_definition(self, method);
    }

    fn visit_ts_property_signature(&mut self, property: &TSPropertySignature<'ast>) {
        self.report_bigint_key(&property.key, property.computed);
        walk::walk_ts_property_signature(self, property);
    }

    fn visit_ts_method_signature(&mut self, method: &TSMethodSignature<'ast>) {
        self.report_bigint_key(&method.key, method.computed);
        walk::walk_ts_method_signature(self, method);
    }
}
