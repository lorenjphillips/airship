use super::{
    Hit, Source,
    rules::{boundary, test_file},
};
use crate::boundary::fixture;
use std::{cell::OnceCell, collections::HashMap, path::Path};
use syn::visit::{self, Visit};

const STORAGE: &str = "crates/airship-engine/src/storage/mod.rs";

const METHODS: [&str; 3] = ["open", "open_with_flags", "open_with_flags_and_vfs"];

fn candidate(code: &str) -> bool {
    code.match_indices("Connection").any(|(i, name)| {
        if !boundary(code, i, name.len()) {
            return false;
        }
        let tail = code[i + name.len()..].trim_start();
        if let Some(method) = tail.strip_prefix("::").map(str::trim_start) {
            return METHODS.iter().any(|m| {
                method
                    .strip_prefix(m)
                    .is_some_and(|rest| rest.trim_start().starts_with('('))
            });
        }
        tail.starts_with("as")
            && boundary(tail, 0, 2)
            && code[..i]
                .rsplit(';')
                .next()
                .is_some_and(|prefix| prefix.contains("use") && prefix.contains("rusqlite"))
    })
}

struct Parent<'a> {
    file: &'a Source,
    modules: OnceCell<Vec<syn::ItemMod>>,
}

impl Parent<'_> {
    fn declarations(&self) -> &[syn::ItemMod] {
        self.modules.get_or_init(|| {
            let mut modules = Vec::new();
            let Some(lexed) = &self.file.lexed else {
                return modules;
            };
            let mut start = 0;
            let mut depth = 0usize;
            for (i, byte) in lexed.masked.bytes().enumerate() {
                match byte {
                    b'{' | b'(' | b'[' => depth += 1,
                    b'}' | b')' | b']' => depth = depth.saturating_sub(1),
                    b';' if depth == 0 => {
                        if lexed.masked[start..i].contains("mod")
                            && let Ok(mut parsed) = syn::parse_file(&self.file.src[start..=i])
                            && let Some(syn::Item::Mod(decl)) = parsed.items.pop()
                        {
                            modules.push(decl);
                        }
                        start = i + 1;
                    }
                    _ => {}
                }
                if depth == 0 && byte == b'}' {
                    start = i + 1;
                }
            }
            modules
        })
    }
}

type Files<'a> = HashMap<&'a Path, Parent<'a>>;

fn test_module(files: &Files<'_>, path: &Path) -> bool {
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
        let mut test_only = false;
        let mut production = false;
        for parent_path in parents {
            let Some(file) = files.get(parent_path.as_path()) else {
                continue;
            };
            for m in file.declarations() {
                if m.ident == name.to_string_lossy().as_ref() {
                    if fixture(&m.attrs) {
                        test_only = true;
                    } else {
                        production = true;
                    }
                }
            }
        }
        if test_only {
            return !production;
        }
        if parent.ends_with("src") {
            break;
        }
        module.pop();
    }
    false
}

struct Opens<'a> {
    path: &'a str,
    hits: &'a mut Vec<Hit>,
}

impl Opens<'_> {
    fn imports(&mut self, tree: &syn::UseTree, rusqlite: bool) {
        match tree {
            syn::UseTree::Path(path) if !rusqlite && path.ident == "rusqlite" => {
                self.imports(&path.tree, true);
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.imports(item, rusqlite);
                }
            }
            syn::UseTree::Rename(alias)
                if rusqlite && alias.ident == "Connection" && alias.rename != "Connection" =>
            {
                self.hits.push(Hit {
                    path: self.path.into(),
                    line: alias.ident.span().start().line,
                    rule: "sqlite-open",
                    message: "import rusqlite::Connection under its own name".into(),
                    count: 1,
                });
            }
            _ => {}
        }
    }
}

impl<'ast> Visit<'ast> for Opens<'_> {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !fixture(&item.attrs) {
            self.imports(&item.tree, false);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if !fixture(&item.attrs) {
            visit::visit_item_impl(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !fixture(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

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
            && METHODS.iter().any(|m| method.ident == *m)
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
    let index: Files = files
        .iter()
        .filter(|f| f.path.starts_with("crates/") && f.path.ends_with(".rs"))
        .map(|f| {
            (
                Path::new(&f.path),
                Parent {
                    file: f,
                    modules: OnceCell::new(),
                },
            )
        })
        .collect();
    for file in files {
        if file.path.starts_with("crates/")
            && file.path.ends_with(".rs")
            && !test_file(&file.path)
            && file.lexed.as_ref().is_some_and(|l| candidate(&l.masked))
            && !test_module(&index, Path::new(&file.path))
            && let Ok(parsed) = syn::parse_file(&file.src)
            && !fixture(&parsed.attrs)
        {
            Opens {
                path: &file.path,
                hits,
            }
            .visit_file(&parsed);
        }
    }
}
