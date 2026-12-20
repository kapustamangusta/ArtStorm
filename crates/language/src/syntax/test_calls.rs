use super::{Language, Node, Syntax, visit_nodes};
use std::ops::Range;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestCall {
    pub bytes: Range<usize>,
    pub name: String,
    pub suite: bool,
}

impl Syntax {
    pub fn test_calls(&self) -> Vec<TestCall> {
        if matches!(self.language, Language::Rust | Language::Python) {
            return Vec::new();
        }
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        let mut calls = Vec::new();
        // Preorder traversal keeps enclosing describe calls on the stack.
        // An unknown suite title also makes its descendants unaddressable.
        let mut suites: Vec<(usize, Option<String>)> = Vec::new();
        visit_nodes(tree, |node| {
            if node.kind() != "call_expression" {
                return;
            }
            while suites
                .last()
                .is_some_and(|(end, _)| *end <= node.start_byte())
            {
                suites.pop();
            }
            let Some((suite, title)) = declaration(node, &self.text) else {
                return;
            };
            let name = title.and_then(|title| match suites.last() {
                Some((_, parent)) => Some(format!("{} {title}", parent.as_ref()?)),
                None => Some(title),
            });
            if suite {
                suites.push((node.end_byte(), name.clone()));
            }
            if let Some(name) = name {
                calls.push(TestCall {
                    bytes: node.byte_range(),
                    name,
                    suite,
                });
            }
        });
        calls
    }
}

fn declaration(node: Node<'_>, text: &str) -> Option<(bool, Option<String>)> {
    let mut callee = node.child_by_field_name("function")?;
    // In describe.each(cases)('title', fn), the outer call spans the body.
    // Its runtime suite names cannot be determined from the source.
    let factory = callee.kind() == "call_expression";
    if factory {
        callee = callee.child_by_field_name("function")?;
    }
    let mut dynamic = false;
    let mut todo = false;
    while callee.kind() == "member_expression" {
        let property = callee.child_by_field_name("property")?;
        match &text[property.byte_range()] {
            "only" | "skip" | "concurrent" | "sequential" | "fails" | "failing" => (),
            "todo" => todo = true,
            "each" | "for" | "skipIf" | "runIf" => dynamic = true,
            _ => return None,
        }
        callee = callee.child_by_field_name("object")?;
    }
    if factory != dynamic {
        return None;
    }
    let suite = match &text[callee.byte_range()] {
        "describe" => true,
        "it" | "test" => false,
        _ => return None,
    };
    let args = node.child_by_field_name("arguments")?;
    let mut cursor = args.walk();
    let mut children = args
        .named_children(&mut cursor)
        .filter(|child| !child.is_extra());
    let title = children.next()?;
    if children.next().is_none() && !todo {
        return None;
    }
    let name = if dynamic
        || !matches!(title.kind(), "string" | "template_string")
        || title.has_error()
        || title
            .named_children(&mut title.walk())
            .any(|child| child.kind() == "template_substitution")
    {
        None
    } else {
        literal(&text[title.byte_range()])
    };
    Some((suite, name))
}

fn literal(raw: &str) -> Option<String> {
    let mut chars = raw.get(1..raw.len().checked_sub(1)?)?.chars();
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            value.push(ch);
            continue;
        }
        value.push(match chars.next()? {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'b' => '\x08',
            'f' => '\x0c',
            'v' => '\x0b',
            '\n' => continue,
            '0' => '\0',
            '1'..='9' => return None,
            code @ ('u' | 'x') => {
                let digits: String = if code == 'u' && chars.as_str().starts_with('{') {
                    chars.next();
                    chars.by_ref().take_while(|ch| *ch != '}').collect()
                } else {
                    chars
                        .by_ref()
                        .take(if code == 'u' { 4 } else { 2 })
                        .collect()
                };
                char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?
            }
            ch => ch,
        });
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_and_multiline_titles_are_scoped_by_syntax() {
        for language in [
            Language::JavaScript,
            Language::Jsx,
            Language::TypeScript,
            Language::Tsx,
        ] {
            let mut syntax = Syntax::new(language).unwrap();
            let text = r#"
                // test('a', fn)
                const x = "it('b', fn)";
                regex.test('c'); obj.describe('d', fn);
                describe.only('Корзина', () => {
                    describe("Cart", () => { it(
                        /* label */ 'tax [USD]+', fn); test.skip('it\'s \u0031', fn) });
                    test(`цена`, fn);
                });
                describe(group, () => { it('unknown', fn) });
                describe.each([1, 2])('group %s', () => { test('dynamic', fn) });
                test('not a test');
                test(`price ${n}`, fn);
                it('last', fn);
            "#;
            syntax.update(text.into());
            let calls = syntax.test_calls();
            assert_eq!(
                calls
                    .iter()
                    .map(|call| (call.name.as_str(), call.suite))
                    .collect::<Vec<_>>(),
                [
                    ("Корзина", true),
                    ("Корзина Cart", true),
                    ("Корзина Cart tax [USD]+", false),
                    ("Корзина Cart it's 1", false),
                    ("Корзина цена", false),
                    ("last", false)
                ]
            );
            assert_eq!(&text[calls[5].bytes.clone()], "it('last', fn)");
            syntax.update("test('new', fn)".into());
            assert_eq!(syntax.test_calls().len(), 1);
        }
    }
}
