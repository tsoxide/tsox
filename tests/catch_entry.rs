use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// A `catch` is entered from the start of its `try` and from just after every assignment in it,
// as well as from its end. Every expectation is from tsc 6.0.3.

fn found(source: &str) -> Vec<(usize, u32)> {
    let options = CheckOptions {
        strict: true,
        no_implicit_any: true,
        ..CheckOptions::default()
    };
    let mut worker = Worker::new();
    let ctx = UnitContext::new(FileId::ROOT, "t.ts", source).with_options(options);
    let result = worker.check_unit(&ctx).expect("the unit checks");
    let mut out: Vec<(usize, u32)> = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .filter_map(|d| {
            let code = d.code.tsc_code()?;
            matches!(code, 2322 | 18047 | 18048)
                .then(|| (source[..d.start as usize].matches('\n').count() + 1, code))
        })
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn the_catch_sees_every_value_assigned_in_the_try() {
    let source = "export function f() {\n  let x: string | number = \"a\";\n  try {\n    x = 1;\n    x = \"b\";\n    JSON.parse(\"\");\n  } catch {\n    const n: number = x;\n  }\n}\n";
    assert_eq!(found(source), vec![(8, 2322)]);
}

#[test]
fn a_narrowing_made_inside_the_try_does_not_reach_the_catch() {
    let source = "export function g(v: string | undefined) {\n  let y = v;\n  try {\n    if (!y) { throw new Error(); }\n    y.length;\n  } catch (e) {\n    y.length;\n  }\n}\n";
    assert_eq!(found(source), vec![(7, 18048)]);
}

#[test]
fn the_value_before_the_try_reaches_the_catch() {
    let source = "export function h() {\n  let z: string | null = null;\n  try {\n    z = \"s\";\n    z.length;\n  } catch {\n    z.length;\n  }\n}\n";
    assert_eq!(found(source), vec![(7, 18047)]);
}
