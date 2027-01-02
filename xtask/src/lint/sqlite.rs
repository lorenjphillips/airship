use super::{Hit, Source, rules::test_file};
use crate::boundary::fixture;
use std::path::Path;
use syn::visit::{self, Visit};

const STORAGE: &str = "crates/airship-engine/src/storage/mod.rs";

fn test_module(files: &[Source], path: &Path) -> bool {
    let mut module = if path.ends_with("mod.rs") {
        path.parent().unwrap_or(path).to_owned()
    } else {
        path.with_extension("")
    };
    while let Some(parent) = module.parent() {
        let Some(name) = module.file_name() else {
            break;
        };
        let parents = [
            parent.join("mod.rs"),
            parent.with_extension("rs"),
            parent.join("lib.rs"),
            parent.join("main.rs"),
        ];
        if files.iter().any(|file| {
            parents.iter().any(|p| p == Path::new(&file.path))
                && file.src.contains("cfg")
                && syn::parse_file(&file.src).is_ok_and(|parsed| {
                    parsed.items.iter().any(|item| {
                        matches!(item, syn::Item::Mod(m) if m.content.is_none()
                            && m.ident == name.to_string_lossy().as_ref() && fixture(&m.attrs))
                    })
                })
        }) {
            return true;
        }
        module.pop();
    }
    false
}

struct Opens<'a> {
    path: &'a str,
    hits: &'a mut Vec<Hit>,
}

impl<'ast> Visit<'ast> for Opens<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !fixture(&item.attrs) && item.ident != "tests" {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if fixture(&item.attrs) || self.path == STORAGE && item.sig.ident == "open_connection" {
            return;
        }
        visit::visit_item_fn(self, item);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(func) = call.func.as_ref()
            && let mut parts = func.path.segments.iter().rev()
            && let Some(method) = parts.next()
            && (method.ident == "open" || method.ident == "open_with_flags")
            && parts.next().is_some_and(|s| s.ident == "Connection")
            && !matches!(call.args.first(), Some(syn::Expr::Lit(arg))
                if matches!(&arg.lit, syn::Lit::Str(s) if s.value() == ":memory:"))
        {
            self.hits.push(Hit {
                path: self.path.into(),
                line: method.ident.span().start().line,
                rule: "sqlite-open",
                message: "use storage::open_connection for stable SQLite plans".into(),
                count: 1,
            });
        }
        visit::visit_expr_call(self, call);
    }
}

pub(super) fn check(files: &[Source], hits: &mut Vec<Hit>) {
    for file in files {
        if file.path.starts_with("crates/")
            && file.path.ends_with(".rs")
            && !test_file(&file.path)
            && file.src.contains("Connection")
            && file.src.contains("open")
            && let Ok(parsed) = syn::parse_file(&file.src)
            && !fixture(&parsed.attrs)
        {
            let before = hits.len();
            Opens {
                path: &file.path,
                hits,
            }
            .visit_file(&parsed);
            if hits.len() > before && test_module(files, Path::new(&file.path)) {
                hits.truncate(before);
            }
        }
    }
}
