// How deeply a source file nests its brackets, found without recursing.
//
// Problem: the parser recurses once per level of nesting, and so does the semantic builder
// after it. A stack overflow is an abort, and nothing in the checker can stop the parser
// from walking into one, so a file nested far enough took the whole run down.
// Tried: the depth guard in the checker's own walks, which cannot reach the parser's; and a
// bigger stack, which moves the limit and does not remove it.
// Picked: count the nesting of `(`, `[` and `{` in one pass over the bytes, before the
// parser sees the file, and refuse a file past a limit with an error that says so. The
// count skips comments, strings and template literals, so brackets inside them do not add
// to it, and it uses a counter and not recursion, so it is safe at any depth.
// Cost: it is a count and not a parse. A regular expression literal that contains a quote
// or a backtick can confuse it for the rest of the line, or until the next backtick, which
// can hide some nesting from the count or add some to it. The limit is far above what
// real code reaches, so that matters only for a file built to be deep.
// Extended (E8): three shapes with no brackets to count (a conditional chain `c ? 1 : c ? 2 : ...`,
// an arrow chain `y => y => ...` and nested generic arguments `Array<Array<...>>`) recurse in the
// parser as deeply as a bracket nest does and aborted at 100,000 levels. A `?` that starts a
// conditional and a `=>` each add one to a chain counter, and a `<` that follows a name adds one
// to an angle counter until a `>` takes it off; both are counted on top of the brackets at the
// same level, so the answer is how far the parser would recurse. The chain counter starts again
// after a `,` or `;` and at a line that starts a new statement; the angle counter after a `;`.
// Cost: a `<` that is less-than counts like an opening generic until the next `;`, so a run of
// thousands of comparisons in one statement would be refused, which real code does not hold.
// Now: used before every parse, in the checker and in the walk that finds a file's imports,
// with the limit in `stack_guard::MAX_BRACKET_DEPTH`. Bracketed nesting is refused at any
// depth, measured at 20,000, 100,000 and 200,000. Three shapes with no brackets to count can
// still abort a debug build at default stacks: a flat chain (`a + b + ...`, `o.a.a.a`,
// `c ? 1 : c ? 2 : ...`, `() => () => ...`) at 200,000 terms, a call chain (`o().a().a()`) at
// 100,000, and nested generic arguments (`Array<Array<...>>`) at 100,000. A `<` cannot be
// counted without a parse, since it is also less-than. None of them is code anyone writes.

/// The deepest nesting of `(`, `[` and `{` in `source`, ignoring brackets in comments,
/// strings and template literals. A closing bracket with nothing open does not go below
/// zero, so a stray one does not hide later nesting.
pub fn max_bracket_depth(source: &str) -> usize {
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut deepest = 0usize;
    // Conditional and arrow links, and open generic arguments, at the current bracket level,
    // and the same pair for each enclosing level.
    let mut chain = 0usize;
    let mut angle = 0usize;
    let mut enclosing: Vec<(usize, usize)> = Vec::new();
    // The depth at which each `${` inside a template literal was opened, so the `}` that
    // closes it returns to the template instead of to code.
    let mut interpolations: Vec<usize> = Vec::new();
    let mut in_template = false;
    let mut index = 0usize;

    while index < bytes.len() {
        let byte = bytes[index];

        if in_template {
            match byte {
                b'\\' => index += 1,
                b'`' => in_template = false,
                b'$' if bytes.get(index + 1) == Some(&b'{') => {
                    depth += 1;
                    enclosing.push((chain, angle));
                    chain = 0;
                    angle = 0;
                    deepest = deepest.max(depth);
                    interpolations.push(depth);
                    in_template = false;
                    index += 1;
                }
                _ => {}
            }
            index += 1;
            continue;
        }

        match byte {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                continue;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index < bytes.len()
                    && !(bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/'))
                {
                    index += 1;
                }
                index += 2;
                continue;
            }
            b'\'' | b'"' => {
                // A string ends at its quote or at the end of the line.
                index += 1;
                while index < bytes.len() && bytes[index] != byte && bytes[index] != b'\n' {
                    if bytes[index] == b'\\' {
                        index += 1;
                    }
                    index += 1;
                }
            }
            b'`' => in_template = true,
            b'(' | b'[' | b'{' => {
                depth += 1;
                enclosing.push((chain, angle));
                chain = 0;
                angle = 0;
                deepest = deepest.max(depth);
            }
            b')' | b']' => {
                depth = depth.saturating_sub(1);
                (chain, angle) = enclosing.pop().unwrap_or((0, 0));
            }
            b'}' => {
                if interpolations.last() == Some(&depth) {
                    interpolations.pop();
                    in_template = true;
                }
                depth = depth.saturating_sub(1);
                (chain, angle) = enclosing.pop().unwrap_or((0, 0));
            }
            // A conditional's `?`. Not `?.`, not `??`, and not the `?:` of an optional member.
            b'?' => match bytes.get(index + 1) {
                Some(b'?') => index += 1,
                Some(b'.' | b':' | b')' | b',') => {}
                _ => {
                    chain += 1;
                    deepest = deepest.max(depth + chain + angle);
                }
            },
            b'=' if bytes.get(index + 1) == Some(&b'>') => {
                chain += 1;
                deepest = deepest.max(depth + chain + angle);
                index += 1;
            }
            b'<' => {
                let after_name = index > 0
                    && (bytes[index - 1].is_ascii_alphanumeric()
                        || bytes[index - 1] == b'_'
                        || bytes[index - 1] == b'$');
                if after_name && !matches!(bytes.get(index + 1), Some(b'=' | b'<')) {
                    angle += 1;
                    deepest = deepest.max(depth + chain + angle);
                }
            }
            b'>' if index > 0 && bytes[index - 1] != b'=' => angle = angle.saturating_sub(1),
            b';' => {
                chain = 0;
                angle = 0;
            }
            b',' => chain = 0,
            // `else if` chains nest one level per link in the parser, with no bracket on the
            // outside of the chain to count, so each link counts like a conditional's `?`. A
            // plain `if` starts a chain over.
            b'e' if is_word(bytes, index, b"else") && followed_by_if(bytes, index + 4) => {
                chain += 1;
                deepest = deepest.max(depth + chain + angle);
                index += 3;
            }
            b'i' if is_word(bytes, index, b"if") && !preceded_by_else(bytes, index) => chain = 0,
            b'\n' if starts_a_statement(&bytes[index + 1..]) => {
                chain = 0;
                angle = 0;
            }
            _ => {}
        }
        index += 1;
    }
    deepest
}

/// The most array suffixes, `[]`, written one after another (`number[][][]`) in `source`,
/// ignoring comments and strings as little as a scan allows: a run is a string of `[`, `]`
/// pairs with only whitespace between. No bracket stays open in such a chain, so
/// `max_bracket_depth` does not see it, yet the parser builds one type per pair and the
/// semantic walk after it recurses through them. Measured to abort a non-debug build at 500,000
/// and to run at 200,000.
pub fn longest_array_suffix_chain(source: &str) -> usize {
    let bytes = source.as_bytes();
    let (mut longest, mut run, mut index) = (0usize, 0usize, 0usize);
    while index < bytes.len() {
        match bytes[index] {
            b'[' => {
                let skip = bytes[index + 1..]
                    .iter()
                    .take_while(|b| b.is_ascii_whitespace())
                    .count();
                if bytes.get(index + 1 + skip) == Some(&b']') {
                    run += 1;
                    longest = longest.max(run);
                    index += skip + 2;
                    continue;
                }
                run = 0;
            }
            b if b.is_ascii_whitespace() => {}
            _ => run = 0,
        }
        index += 1;
    }
    longest
}

/// Why `source` must not be parsed, if it nests past what the parser's and the semantic walk's
/// recursion survive: brackets past `MAX_BRACKET_DEPTH`, or an array suffix chain past
/// `MAX_ARRAY_SUFFIX_CHAIN`.
pub fn nesting_refusal(source: &str) -> Option<String> {
    use crate::stack_guard::{MAX_ARRAY_SUFFIX_CHAIN, MAX_BRACKET_DEPTH};
    let depth = max_bracket_depth(source);
    if depth > MAX_BRACKET_DEPTH {
        return Some(format!(
            "brackets nest {depth} levels deep, past the limit of {MAX_BRACKET_DEPTH}; the file was not parsed"
        ));
    }
    let chain = longest_array_suffix_chain(source);
    if chain > MAX_ARRAY_SUFFIX_CHAIN {
        return Some(format!(
            "an array type chains {chain} suffixes, past the limit of {MAX_ARRAY_SUFFIX_CHAIN}; the file was not parsed"
        ));
    }
    None
}

fn is_word(bytes: &[u8], at: usize, word: &[u8]) -> bool {
    let name_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    bytes[at..].starts_with(word)
        && (at == 0 || !name_byte(bytes[at - 1]))
        && bytes.get(at + word.len()).is_none_or(|b| !name_byte(*b))
}

// Whether the next word after `at`, past whitespace, is `if`.
fn followed_by_if(bytes: &[u8], at: usize) -> bool {
    let rest = &bytes[at..];
    let skip = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
    skip > 0 && is_word(rest, skip, b"if")
}

// Whether the word before `at`, past whitespace, is `else`.
fn preceded_by_else(bytes: &[u8], at: usize) -> bool {
    let end = bytes[..at]
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(0, |i| i + 1);
    end >= 4 && is_word(&bytes[..end], end - 4, b"else")
}

// Whether the text after a line break begins a new statement, by its first word, so a file
// that leaves out its semicolons does not add its arrows up across statements.
fn starts_a_statement(rest: &[u8]) -> bool {
    const WORDS: [&[u8]; 15] = [
        b"const ",
        b"let ",
        b"var ",
        b"function ",
        b"class ",
        b"export ",
        b"import ",
        b"interface ",
        b"type ",
        b"enum ",
        b"declare ",
        b"return ",
        b"if ",
        b"for ",
        b"while ",
    ];
    let start = rest
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(rest.len());
    let rest = &rest[start..];
    WORDS.iter().any(|word| rest.starts_with(word))
}

#[cfg(test)]
mod tests {
    use super::max_bracket_depth;

    #[test]
    fn plain_nesting_is_counted() {
        assert_eq!(max_bracket_depth(""), 0);
        assert_eq!(max_bracket_depth("const a = 1;"), 0);
        assert_eq!(max_bracket_depth("f(g([{}]))"), 4);
        assert_eq!(max_bracket_depth("{ { } } { }"), 2);
    }

    #[test]
    fn an_array_suffix_chain_is_measured_and_refused_past_its_limit() {
        use super::{longest_array_suffix_chain, nesting_refusal};
        assert_eq!(longest_array_suffix_chain("type T = number[][][];"), 3);
        assert_eq!(longest_array_suffix_chain("a[ ][\n]; b[]"), 2);
        assert_eq!(longest_array_suffix_chain("const a = [1, [2]];"), 0);
        assert_eq!(longest_array_suffix_chain("x[0][]"), 1);
        let long = format!(
            "type T = number{};",
            "[]".repeat(crate::stack_guard::MAX_ARRAY_SUFFIX_CHAIN + 1)
        );
        assert!(nesting_refusal(&long).is_some());
        assert!(nesting_refusal("type T = number[][];").is_none());
    }

    #[test]
    fn a_stray_closer_does_not_hide_later_nesting() {
        assert_eq!(max_bracket_depth(")))) ((("), 3);
    }

    #[test]
    fn brackets_in_comments_and_strings_are_ignored() {
        assert_eq!(max_bracket_depth("// (((((\nf()"), 1);
        assert_eq!(max_bracket_depth("/* [[[[ */ f()"), 1);
        assert_eq!(max_bracket_depth("const s = '((((' + \"[[[[\";"), 0);
        assert_eq!(max_bracket_depth("const s = 'it\\'s (((';"), 0);
    }

    #[test]
    fn an_unterminated_string_ends_at_the_line() {
        assert_eq!(max_bracket_depth("const s = 'oops\n((("), 3);
    }

    #[test]
    fn a_template_literal_hides_its_text_but_not_its_interpolations() {
        assert_eq!(max_bracket_depth("`((((`"), 0);
        assert_eq!(max_bracket_depth("`a ${ f(g(1)) } b ((((`"), 3);
        // The interpolation returns to the template, so the brackets after it are text.
        assert_eq!(max_bracket_depth("`${x}(((` + f()"), 1);
        assert_eq!(max_bracket_depth("`${ `${ (1) }` }`"), 3);
    }

    #[test]
    fn a_conditional_chain_an_arrow_chain_and_nested_generics_count_as_depth() {
        let ternary = "c ? 1 : ".repeat(10_000) + "2";
        assert!(max_bracket_depth(&ternary) >= 10_000);
        let arrows = "y => ".repeat(10_000) + "y";
        assert!(max_bracket_depth(&arrows) >= 10_000);
        let generics = format!(
            "type T = {}number{};",
            "Array<".repeat(10_000),
            ">".repeat(10_000)
        );
        assert!(max_bracket_depth(&generics) >= 10_000);
    }

    #[test]
    fn an_else_if_chain_counts_as_depth_and_separate_chains_do_not_add_up() {
        let chain = "if (a) { n = 1; }".to_string() + &" else if (a) { n = 1; }".repeat(5_000);
        assert!(max_bracket_depth(&chain) >= 5_000);
        let separate = "if (a) { n = 1; } else if (b) { n = 2; } else { n = 3; }\n".repeat(5_000);
        assert!(max_bracket_depth(&separate) < 10);
        let minified = "if(a){n=1}else if(b){n=2}".repeat(5_000);
        assert!(max_bracket_depth(&minified) < 10);
    }

    #[test]
    fn ordinary_code_with_many_arrows_comparisons_and_optionals_stays_shallow() {
        // Separate statements, calls, comma-separated items and optional members do not add up.
        let statements = "const f = (x) => x ? 1 : 2;\n".repeat(20_000);
        assert!(max_bracket_depth(&statements) < 10);
        let no_semicolons = "const f = x => x\n".repeat(20_000);
        assert!(max_bracket_depth(&no_semicolons) < 10);
        let calls = "a.map(x => x), ".repeat(20_000);
        assert!(max_bracket_depth(&calls) < 10);
        let optionals = format!("interface I {{ {} }}", "a?: string;\n".repeat(20_000));
        assert!(max_bracket_depth(&optionals) < 10);
        assert!(max_bracket_depth("for (let i = 0; i < n; i++) { a?.b ?? c; }") < 10);
        assert!(max_bracket_depth("const m: Map<string, Array<number>> = f<T>(x);") < 10);
    }

    #[test]
    fn a_very_deep_file_is_counted_without_recursion() {
        let source = format!("{}1{}", "(".repeat(2_000_000), ")".repeat(2_000_000));
        assert_eq!(max_bracket_depth(&source), 2_000_000);
    }
}
