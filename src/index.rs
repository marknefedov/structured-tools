//! Declarations in one file, from syntax alone.
use std::ops::Range;
use std::path::Path;
use tree_sitter::{Language, Node, Parser, Tree};

const LIMIT: usize = 60_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Go,
    Rust,
    Python,
    Script,
}

impl Lang {
    pub const ALL: [Self; 4] = [Self::Go, Self::Rust, Self::Python, Self::Script];

    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::ALL
            .into_iter()
            .find(|l| l.extensions().contains(&ext))
    }
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Go => &["go"],
            Self::Rust => &["rs"],
            Self::Python => &["py", "pyi"],
            Self::Script => &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"],
        }
    }
    pub fn patterns(self) -> impl Iterator<Item = String> {
        self.extensions().iter().map(|e| format!("*.{e}"))
    }
    pub fn word(self, c: char) -> bool {
        c == '_' || c.is_alphanumeric() || (self == Self::Script && c == '$')
    }
}

pub fn parse(path: &Path, text: &str) -> Option<Tree> {
    let grammar: Language = match Lang::of(path)? {
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::Script => match path.extension()?.to_str()? {
            "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
            _ => tree_sitter_javascript::LANGUAGE.into(),
        },
    };
    let mut parser = Parser::new();
    parser.set_language(&grammar).ok()?;
    parser.parse(text, None)
}

#[derive(Clone, Debug)]
pub struct Decl {
    /// Enclosing declarations and the name itself, as in Heap.Delete.
    pub path: Vec<String>,
    /// The whole declaration with decorators and export keywords.
    pub span: Range<usize>,
    /// One-based first and last line.
    pub lines: (usize, usize),
    /// Byte offset of the name.
    pub at: usize,
    /// Byte offset where the part that callers cannot see starts.
    pub head: usize,
    /// A constant, field or variable rather than a function or type.
    pub detail: bool,
}

impl Decl {
    pub fn label(&self) -> String {
        self.path.join(".")
    }
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }
}

// Heap.Delete, Heap::Delete, Heap/Delete, Heap#Delete, (*Heap[T]).Delete and
// Heap<T>.Delete name the same path.
pub fn segments(name: &str) -> Vec<String> {
    let mut flat = String::new();
    let mut depth = 0;
    let receiver = name.trim_start_matches('/').starts_with("(*");
    for c in name.chars() {
        depth += i32::from(matches!(c, '<' | '['));
        if depth == 0 && !matches!(c, '(' | ')' | '&') {
            flat.push(c);
        }
        depth -= i32::from(matches!(c, '>' | ']') && depth > 0);
    }
    let flat = flat.replace("::", ".").replace(['/', '#'], ".");
    let flat = flat.trim_start_matches('.');
    let flat = if receiver {
        flat.trim_start_matches('*')
    } else {
        flat
    };
    flat.split('.')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn glob(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((head, tail)) => text.strip_prefix(head).is_some_and(|rest| {
            (0..=rest.len())
                .filter(|i| rest.is_char_boundary(*i))
                .any(|i| glob(tail, &rest[i..]))
        }),
    }
}

/// The query names the end of the path.
pub fn matches(query: &[String], path: &[String]) -> bool {
    path.len() >= query.len()
        && path[path.len() - query.len()..]
            .iter()
            .zip(query)
            .all(|(have, want)| glob(want, have))
}

// A function, or one passed to a wrapper that gives it back, such as
// memo(() => ...) or Effect.fn("name")(function* () { ... }).
fn callable<'t>(mut value: Node<'t>, source: &str) -> Option<Node<'t>> {
    const USES: &[&str] = &[
        "map",
        "flatMap",
        "filter",
        "reduce",
        "find",
        "findIndex",
        "findLast",
        "some",
        "every",
        "forEach",
        "sort",
        "toSorted",
        "then",
        "catch",
        "finally",
        "replace",
        "replaceAll",
        "from",
    ];
    let function = |kind: &str| {
        matches!(
            kind,
            "arrow_function" | "function_expression" | "generator_function"
        )
    };
    while matches!(
        value.kind(),
        "as_expression" | "satisfies_expression" | "parenthesized_expression"
    ) {
        value = value.named_child(0)?;
    }
    if function(value.kind()) {
        return Some(value);
    }
    while value.kind() == "call_expression" {
        let callee = value.child_by_field_name("function")?;
        let name = &source[callee.byte_range()];
        let last = name.rsplit('.').next().unwrap_or_default();
        let args = value.child_by_field_name("arguments")?;
        let passed = args
            .named_children(&mut args.walk())
            .find(|a| function(a.kind()));
        if passed.is_some() {
            return passed.filter(|_| !USES.contains(&last));
        }
        value = callee;
    }
    None
}

fn declaration<'t>(node: Node<'t>, source: &str) -> Option<(Vec<String>, Node<'t>)> {
    let field = match node.kind() {
        "function_definition"
        | "class_definition"
        | "function_declaration"
        | "generator_function_declaration"
        | "function_signature"
        | "class_declaration"
        | "abstract_class_declaration"
        | "interface_declaration"
        | "method_definition"
        | "method_signature"
        | "abstract_method_signature"
        | "type_alias_declaration"
        | "enum_declaration"
        | "internal_module"
        | "type_alias"
        | "type_spec"
        | "method_elem"
        | "function_item"
        | "function_signature_item"
        | "trait_item"
        | "enum_item"
        | "struct_item"
        | "union_item"
        | "type_item"
        | "mod_item"
        | "macro_definition" => "name",
        "method_declaration" => {
            let receiver = node.child_by_field_name("receiver")?.named_child(0)?;
            let ty = receiver.child_by_field_name("type")?;
            let name = node.child_by_field_name("name")?;
            let mut path = segments(source[ty.byte_range()].trim_start_matches('*'));
            path.push(source[name.byte_range()].to_owned());
            return Some((path, name));
        }
        "variable_declarator" | "public_field_definition" | "field_definition" => {
            let value = node.child_by_field_name("value")?;
            if value.kind() != "class" && callable(value, source).is_none() {
                return None;
            }
            if node.kind() == "field_definition" {
                "property"
            } else {
                "name"
            }
        }
        "pair" if callable(node.child_by_field_name("value")?, source).is_some() => "key",
        _ => return None,
    };
    let name = node.child_by_field_name(field)?;
    let text = source[name.byte_range()].trim_matches(['"', '\'']);
    let ok = !text.is_empty() && !text.contains(char::is_control);
    ok.then(|| (vec![text.to_owned()], name))
}

// Constants, fields and variables outside function bodies.
fn details<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let field = match node.kind() {
        "const_spec" | "var_spec" | "const_item" | "static_item" | "variable_declarator"
            if outside(node) =>
        {
            "name"
        }
        "assignment" if outside(node) => "left",
        "field_declaration"
        | "enum_variant"
        | "associated_type"
        | "property_signature"
        | "public_field_definition"
        | "enum_assignment" => "name",
        "field_definition" => "property",
        "required_parameter"
            if node
                .named_child(0)
                .is_some_and(|c| c.kind() == "accessibility_modifier") =>
        {
            "pattern"
        }
        "property_identifier" if node.parent().is_some_and(|p| p.kind() == "enum_body") => {
            return vec![node];
        }
        _ => return vec![],
    };
    node.children_by_field_name(field, &mut node.walk())
        .filter(|n| n.kind().ends_with("identifier"))
        .collect()
}

fn outside(mut node: Node<'_>) -> bool {
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "class_body" | "declaration_list" => return true,
            "block"
                if parent
                    .parent()
                    .is_some_and(|c| c.kind() == "class_definition") =>
            {
                return true;
            }
            "statement_block"
                if parent
                    .parent()
                    .is_some_and(|m| matches!(m.kind(), "internal_module" | "module")) =>
            {
                return true;
            }
            "block" | "statement_block" => return false,
            _ => node = parent,
        }
    }
    true
}

// Include decorators and exports, but not neighbors in one let statement.
fn whole(mut node: Node<'_>) -> Node<'_> {
    if let Some(parent) = node.parent()
        && parent.named_child_count() == 1
        && matches!(
            parent.kind(),
            "lexical_declaration"
                | "variable_declaration"
                | "type_declaration"
                | "const_declaration"
                | "var_declaration"
        )
    {
        node = parent;
    }
    match node.parent() {
        Some(p) if matches!(p.kind(), "decorated_definition" | "export_statement") => p,
        _ => node,
    }
}

pub struct Index {
    pub decls: Vec<Decl>,
}

impl Index {
    /// None for a language without a grammar. The filter picks which
    /// constants, fields and variables to keep.
    pub fn new(path: &Path, text: &str, detail: impl Fn(&str) -> bool) -> Option<Self> {
        let tree = parse(path, text)?;
        let mut cursor = tree.walk();
        let mut decls = vec![];
        let mut scopes: Vec<(usize, Vec<String>)> = vec![];
        // Iterate instead of recursing through arbitrary nesting.
        loop {
            let node = cursor.node();
            while scopes
                .last()
                .is_some_and(|(end, _)| *end <= node.start_byte())
            {
                scopes.pop();
            }
            let above = scopes.last().map(|(_, p)| p.clone()).unwrap_or_default();
            let mut keep = |span: Node<'_>, node: Node<'_>, name: Node<'_>, path, detail| {
                if decls.len() < LIMIT {
                    // Every member of a data type can matter to its users.
                    let data = matches!(
                        node.kind(),
                        "struct_item"
                            | "enum_item"
                            | "union_item"
                            | "trait_item"
                            | "interface_declaration"
                            | "enum_declaration"
                    );
                    let inner = || callable(node.child_by_field_name("value")?, text);
                    let body = node
                        .child_by_field_name("body")
                        .or_else(|| inner()?.child_by_field_name("body"))
                        .filter(|_| !data);
                    decls.push(Decl {
                        path,
                        span: span.byte_range(),
                        lines: (span.start_position().row + 1, span.end_position().row + 1),
                        at: name.start_byte(),
                        head: body.map_or(node.end_byte(), |b| b.start_byte()),
                        detail,
                    });
                }
            };
            if node.kind() == "impl_item" {
                if let Some(ty) = node.child_by_field_name("type") {
                    let path = segments(&text[ty.byte_range()]);
                    let mut full = above;
                    full.extend(path.last().cloned());
                    scopes.push((node.end_byte(), full));
                }
            } else if let Some((name, at)) = declaration(node, text) {
                let mut path = above;
                path.extend(name);
                keep(whole(node), node, at, path.clone(), false);
                scopes.push((node.end_byte(), path));
            } else {
                for item in details(node) {
                    let name = &text[item.byte_range()];
                    if detail(name) {
                        let mut path = above.clone();
                        path.push(name.to_owned());
                        keep(whole(node), node, item, path, true);
                    }
                }
            }
            if !cursor.goto_first_child() {
                while !cursor.goto_next_sibling() {
                    if !cursor.goto_parent() {
                        return Some(Self { decls });
                    }
                }
            }
        }
    }

    /// The innermost declaration around a byte offset.
    pub fn around(&self, at: usize) -> Option<&Decl> {
        self.decls
            .iter()
            .filter(|d| !d.detail && d.span.contains(&at))
            .max_by_key(|d| d.span.start)
    }

    pub fn find(&self, query: &[String]) -> Vec<&Decl> {
        let hits = self.decls.iter().filter(|d| matches(query, &d.path));
        hits.collect()
    }
}

/// One-based line number, its text and the byte column of an offset.
pub fn place(text: &str, at: usize) -> (usize, &str, usize) {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line = text[start..].lines().next().unwrap_or_default();
    (text[..start].matches('\n').count() + 1, line, at - start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(path: &str, text: &str, detail: bool) -> Vec<String> {
        let index = Index::new(Path::new(path), text, |_| detail).unwrap();
        for d in &index.decls {
            assert!(text[d.at..].starts_with(d.name()), "{d:?}");
            assert!(d.span.contains(&d.at) && d.head > d.at, "{d:?}");
        }
        index.decls.iter().map(Decl::label).collect()
    }

    #[test]
    fn spellings_share_one_path() {
        for name in [
            "Heap.Delete",
            "Heap::Delete",
            "Heap/Delete",
            "Heap#Delete",
            "(*Heap[T]).Delete",
            "/(Heap).Delete",
            "Heap<Vec<T>>::Delete",
        ] {
            assert_eq!(segments(name), ["Heap", "Delete"], "{name}");
        }
        let path = segments("pkg.Heap.Delete");
        assert!(matches(&segments("He*.*"), &path));
        assert!(!matches(&segments("Queue.Delete"), &path));
        assert!(!matches(&segments("a.pkg.Heap.Delete"), &path));
    }

    #[test]
    fn go() {
        let text = "package p\n\nconst (\n\tA, B = 1, 2\n)\nvar V = 1\ntype I interface{ Run() }\ntype T[K any] struct{ name string }\nfunc (t *T[K]) Run() { x := 1; const C = 2; _ = x }\nfunc F() {}\n";
        assert_eq!(
            labels("a.go", text, false),
            ["I", "I.Run", "T", "T.Run", "F"]
        );
        assert_eq!(
            labels("a.go", text, true),
            ["A", "B", "V", "I", "I.Run", "T", "T.name", "T.Run", "F"]
        );
    }

    #[test]
    fn rust() {
        let text = "mod m {\n  impl<T> fmt::Display for Wrap<'_, T> { fn fmt(&self) { let y = 1; } }\n}\nenum E { One }\nstruct S { f: u8 }\nconst K: u8 = 1;\ntrait Q { type O; fn go(); }\nmacro_rules! mac { () => {} }\n";
        assert_eq!(
            labels("a.rs", text, true),
            [
                "m",
                "m.Wrap.fmt",
                "E",
                "E.One",
                "S",
                "S.f",
                "K",
                "Q",
                "Q.O",
                "Q.go",
                "mac"
            ]
        );
    }

    #[test]
    fn python() {
        let text = "X = 1\nclass A:\n    y = 2\n    @property\n    def go(self):\n        z = 3\n";
        assert_eq!(labels("a.py", text, true), ["X", "A", "A.y", "A.go"]);
        let index = Index::new(Path::new("a.py"), text, |_| false).unwrap();
        let go = index.find(&segments("A.go"))[0];
        assert_eq!(go.lines, (4, 6));
        assert!(text[go.span.clone()].starts_with("@property\n    def go"));
        assert_eq!(
            index.around(text.find("z =").unwrap()).unwrap().label(),
            "A.go"
        );
        assert_eq!(place(text, go.at), (5, "    def go(self):", 8));
    }

    #[test]
    fn typescript() {
        let text = "export const f = () => 1, g = 2;\nexport class C { constructor(private readonly svc: S) {} #p = 1; run = () => {}; stop(): void {} }\ninterface I { a: string; b(): void }\nenum E { One, Two = 2 }\nnamespace N { export function h() { const inner = 1; } }\n";
        assert_eq!(
            labels("a.ts", text, true),
            [
                "f",
                "g",
                "C",
                "C.constructor",
                "C.constructor.svc",
                "C.#p",
                "C.run",
                "C.stop",
                "I",
                "I.a",
                "I.b",
                "E",
                "E.One",
                "E.Two",
                "N",
                "N.h"
            ]
        );
        let text = "const f = E.fn('f')(function* (a) { const g = E.fn('g')(function* () {}); });\nconst M = memo(() => 1);\nconst n = [1].map((x) => x);\nreturn { remove: E.fn('r')(function* (b) { go(); }), size: 1, stop() {} };";
        assert_eq!(
            labels("a.ts", text, false),
            ["f", "f.g", "M", "remove", "stop"]
        );
        let index = Index::new(Path::new("a.ts"), text, |_| false).unwrap();
        assert!(text[..index.decls[0].head].ends_with("(function* (a) "));
        assert!(Index::new(Path::new("a.c"), "", |_| true).is_none());
    }
}
