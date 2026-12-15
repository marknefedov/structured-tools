//! Disk-only declarations. These ranges are never used as edit targets.
//! Leave unsaved buffers and semantic questions to the language server.
use crate::{Result, lsp::MAX_SOURCE_BYTES, symbols};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use tree_sitter::{Language, Node, Parser};

const USAGE: &str = "usage: structured-tools peek FILE [NAME... | --match TEXT] [--full]";
const BUDGET: usize = 6 * 1024;

fn language(path: &Path) -> Result<Language> {
    let grammar = match path.extension().and_then(|s| s.to_str()).unwrap_or_default() {
        "go" => tree_sitter_go::LANGUAGE,
        "py" | "pyi" => tree_sitter_python::LANGUAGE,
        "rs" => tree_sitter_rust::LANGUAGE,
        "js" | "mjs" | "cjs" | "jsx" => tree_sitter_javascript::LANGUAGE,
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX,
        _ => return Err("peek supports Go, Python, Rust, JS and TS (including JSX/TSX), try read for other languages".into()),
    };
    Ok(grammar.into())
}

fn declaration(node: Node<'_>, source: &str) -> Option<String> {
    let field = match node.kind() {
        "function_definition"
        | "class_definition"
        | "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration"
        | "interface_declaration"
        | "method_definition"
        | "type_alias_declaration"
        | "method_signature"
        | "enum_declaration"
        | "type_alias"
        | "type_spec"
        | "function_item"
        | "function_signature_item"
        | "trait_item"
        | "enum_item"
        | "struct_item"
        | "type_item"
        | "mod_item"
        | "macro_definition" => "name",
        "impl_item" => "type",
        "method_declaration" => {
            let recv = node.child_by_field_name("receiver")?;
            let ty = recv.named_child(0)?.child_by_field_name("type")?;
            let name = node.child_by_field_name("name")?;
            return Some(format!(
                "({}).{}",
                &source[ty.byte_range()],
                &source[name.byte_range()]
            ));
        }
        "variable_declarator" | "public_field_definition" | "field_definition" => {
            let value = node.child_by_field_name("value")?;
            if !matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "class"
            ) {
                return None;
            }
            if node.kind() == "field_definition" {
                "property"
            } else {
                "name"
            }
        }
        _ => return None,
    };
    let mut name = node.child_by_field_name(field)?;
    if name.kind() == "generic_type" {
        name = name.child_by_field_name("type")?;
    }
    let text = &source[name.byte_range()];
    if text.is_empty() || text.contains(char::is_control) {
        return None;
    }
    // A Python property intentionally repeats the same def name. Keep the
    // getter at its usual path and let the setter be requested separately.
    if node.kind() == "function_definition"
        && let Some(parent) = node.parent()
        && parent.kind() == "decorated_definition"
    {
        for decorator in parent.named_children(&mut parent.walk()) {
            if decorator.kind() == "decorator"
                && let Some(target) = source[decorator.byte_range()].strip_prefix('@')
                && let Some((owner, action)) = target.rsplit_once('.')
                && owner == text
                && matches!(action, "setter" | "deleter")
            {
                return Some(target.to_owned());
            }
        }
    }
    Some(text.to_owned())
}

// Include Python decorators and TS exports. Avoid printing unrelated declarations
// from a comma-separated let/const statement.
fn span(mut node: Node<'_>) -> Node<'_> {
    if node.kind() == "variable_declarator"
        && let Some(parent) = node.parent()
        && parent.named_child_count() == 1
        && matches!(
            parent.kind(),
            "lexical_declaration" | "variable_declaration"
        )
    {
        node = parent;
    }
    if let Some(parent) = node.parent()
        && matches!(parent.kind(), "decorated_definition" | "export_statement")
    {
        return parent;
    }
    node
}

struct Index {
    partial: bool,
    names: Vec<Value>,
    spans: Vec<std::ops::Range<usize>>,
    lines: Vec<(usize, usize)>,
}

impl Index {
    fn parse(path: &Path, text: &str) -> Result<Self> {
        let mut parser = Parser::new();
        parser
            .set_language(&language(path)?)
            .map_err(|e| e.to_string())?;
        let tree = parser.parse(text, None).ok_or("parse interrupted")?;

        let mut cursor = tree.walk();
        let mut index = Self {
            partial: tree.root_node().has_error(),
            names: vec![],
            spans: vec![],
            lines: vec![],
        };
        let mut scopes: Vec<(usize, String)> = vec![];
        // Iterate rather than recursing through arbitrary expression nesting.
        loop {
            let node = cursor.node();
            if let Some(name) = declaration(node, text) {
                while scopes
                    .last()
                    .is_some_and(|(end, _)| *end <= node.start_byte())
                {
                    scopes.pop();
                }
                let path = match scopes.last() {
                    Some((_, parent)) => format!("{parent}/{name}"),
                    None => name.clone(),
                };
                ensure!(
                    path.len() <= 512 && index.names.len() < 16384,
                    "declaration limit reached, try read"
                );
                // Rust can split methods across several impls. They contribute
                // scopes, never duplicates of the type declaration.
                if node.kind() != "impl_item" {
                    let range = span(node);
                    index
                    .names
                    .push(json!({"name":name,"name_path":path,"id":index.names.len(),"broken":range.has_error()}));
                    index.spans.push(range.byte_range());
                    index
                        .lines
                        .push((range.start_position().row + 1, range.end_position().row + 1));
                }
                scopes.push((node.end_byte(), path));
            }
            if !cursor.goto_first_child() {
                while !cursor.goto_next_sibling() {
                    if !cursor.goto_parent() {
                        ensure!(
                            !index.partial || index.names.iter().any(|r| r["broken"] == false),
                            "syntax errors or unsupported syntax, try read"
                        );
                        return Ok(index);
                    }
                }
            }
        }
    }

    fn show(&self, id: usize, out: &mut impl Write) -> Result<()> {
        let (start, end) = self.lines[id];
        writeln!(
            out,
            "{start}-{end} {}",
            self.names[id]["name_path"].as_str().unwrap()
        )?;
        Ok(())
    }

    fn outline(&self, filter: &str, out: &mut impl Write) -> Result<()> {
        let filter = filter.to_lowercase();
        let mut count = 0;
        for (i, row) in self.names.iter().enumerate() {
            let field = if filter.contains('/') {
                "name_path"
            } else {
                "name"
            };
            if row[field]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains(&filter)
            {
                if count < 80 {
                    self.show(i, out)?;
                }
                count += 1;
            }
        }
        ensure!(count > 0, "no matching declarations, try read");
        if count > 80 {
            writeln!(out, "{} more, narrow with --match TEXT", count - 80)?;
        }
        Ok(())
    }
}

fn excerpt(body: &str, budget: usize, out: &mut impl Write) -> Result<()> {
    if body.len() <= budget {
        writeln!(out, "{body}")?;
    } else {
        let first = body.floor_char_boundary(budget * 2 / 3);
        let last = body.ceil_char_boundary(body.len() - budget / 3);
        writeln!(
            out,
            "{}\n… {} bytes omitted, use --full …\n{}",
            &body[..first],
            last - first,
            &body[last..]
        )?;
    }
    Ok(())
}

pub fn cli(args: &[OsString]) -> Result<()> {
    let Some((file, args)) = args.split_first() else {
        return Err(USAGE.into());
    };
    if file == "--help" || file == "-h" {
        println!(
            "{USAGE}\nFast disk-only syntax for Go, Python, Rust, JS and TS. List declarations or read up to 16 by name or Type/method. One-based lines. 6 KiB shared across bodies unless --full. Use read for editor buffers."
        );
        return Ok(());
    }
    ensure!(
        !file.is_empty() && !file.to_string_lossy().starts_with('-'),
        "{USAGE}"
    );
    let path = Path::new(file);
    let args = args
        .iter()
        .map(|s| s.to_str().ok_or("expected UTF-8 argument"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let (names, full) = match args.split_last() {
        Some((&"--full", rest)) if !rest.is_empty() => (rest, true),
        _ => (&args[..], false),
    };
    let filter = match names {
        [] => Some(""),
        ["--match", s] if !s.is_empty() && !full => Some(*s),
        _ => {
            ensure!(
                names.len() <= 16
                    && names.iter().enumerate().all(|(i, s)| !s.is_empty()
                        && !s.starts_with('-')
                        && !names[..i].contains(s)),
                "{USAGE}"
            );
            None
        }
    };
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_SOURCE_BYTES,
        "expected a regular file up to 4 MiB"
    );
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= MAX_SOURCE_BYTES, "file exceeds 4 MiB");
    let index = Index::parse(path, &text)?;
    if index.partial {
        eprintln!("partial outline: syntax errors or unsupported syntax, check with read");
    }
    let mut out = io::stdout().lock();
    if let Some(s) = filter {
        return index.outline(s, &mut out);
    }
    let mut failed = false;
    let mut remaining = MAX_SOURCE_BYTES as usize;
    for name in names {
        let row = match symbols::resolve_rows(&index.names, name, true) {
            Ok(row) => row,
            Err(e) => {
                eprintln!("{e}");
                failed = true;
                continue;
            }
        };
        if row["broken"] == true {
            eprintln!("{name}: syntax errors in declaration, try read");
            failed = true;
            continue;
        }
        let id = row["id"].as_u64().unwrap() as usize;
        let body = &text[index.spans[id].clone()];
        if full {
            remaining = remaining
                .checked_sub(body.len())
                .ok_or("combined reads exceed 4 MiB")?;
        }
        index.show(id, &mut out)?;
        excerpt(
            body,
            if full {
                body.len()
            } else {
                BUDGET / names.len()
            },
            &mut out,
        )?;
    }
    ensure!(!failed, "one or more declarations unavailable, try read");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body<'a>(file: &str, text: &'a str, name: &str) -> &'a str {
        let index = Index::parse(Path::new(file), text).unwrap();
        let row = symbols::resolve_rows(&index.names, name, true).unwrap();
        &text[index.spans[row["id"].as_u64().unwrap() as usize].clone()]
    }

    #[test]
    fn declarations_include_decorators_exports_and_receivers() {
        let py = "class A:\n    @classmethod\n    def run(cls):\n        return '✓'\n";
        assert_eq!(body("a.py", py, "A/run"), py[13..].trim_end());
        let go = "package a\nfunc (x *Box[T]) Get() T {return x.value}\n";
        assert_eq!(body("a.go", go, "Box/Get"), go[10..].trim_end());
        let rs = "impl<T> X<T> { fn new() -> Self { unimplemented!() } }";
        assert_eq!(
            body("a.rs", rs, "X/new"),
            "fn new() -> Self { unimplemented!() }"
        );
        let ts = "export const f = (a: string) => a;";
        assert_eq!(body("a.ts", ts, "f"), ts);
        let tsx = "export function Row() { return <div/>; }";
        assert_eq!(body("a.tsx", tsx, "Row"), tsx);
        let js = "const a = () => 1, b = () => 2;";
        assert_eq!(body("a.js", js, "b"), "b = () => 2");
    }

    #[test]
    fn rust_impls_are_scopes_without_shadowing_the_type() {
        let rs = "struct A; impl A { fn a() {} } impl A { fn b() {} }";
        assert_eq!(body("a.rs", rs, "/A"), "struct A;");
        assert_eq!(body("a.rs", rs, "A/a"), "fn a() {}");
        assert_eq!(body("a.rs", rs, "A/b"), "fn b() {}");
    }

    #[test]
    fn ambiguity_is_explicit_and_partial_syntax_is_rejected() {
        let js = "class A { run(){} } class B { run(){} }";
        let idx = Index::parse(Path::new("x.js"), js).unwrap();
        assert!(symbols::resolve_rows(&idx.names, "run", true).is_err());
        assert_eq!(body("x.js", js, "B/run"), "run(){}");
        assert!(Index::parse(Path::new("a.ts"), "function a( {").is_err());
        assert!(Index::parse(Path::new("a.txt"), js).is_err());
        let mut out = vec![];
        idx.outline("a/Ru", &mut out).unwrap();
        assert_eq!(out, b"1-1 A/run\n");
    }

    #[test]
    fn separate_property_accessors_and_report_unrelated_parse_errors() {
        let py = "class A:\n    @property\n    def p(self): return 1\n    @p.setter\n    def p(self, x): pass\n";
        assert!(body("a.py", py, "A/p").starts_with("@property"));
        assert!(body("a.py", py, "A/p.setter").starts_with("@p.setter"));
        let ts = "function f() {}\nfunction g() { let x = ; }";
        let index = Index::parse(Path::new("x.ts"), ts).unwrap();
        assert!(index.partial);
        assert_eq!(body("x.ts", ts, "f"), "function f() {}");
        assert_eq!(index.names[1]["broken"], true);
    }

    #[test]
    fn clipping_is_explicit_and_utf8_safe() {
        let mut out = vec![];
        excerpt("A🙂🙂Z", 6, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "A\n… 8 bytes omitted, use --full …\nZ\n"
        );
    }
}
