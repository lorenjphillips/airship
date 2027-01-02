use std::{fs, io, path::Path};
use syn::visit::{self, Visit};

struct Check<'a> {
    path: &'a str,
    violations: Vec<String>,
    policy: bool,
    runtime: bool,
}
impl Check<'_> {
    fn fail(&mut self, rule: &str) {
        self.violations.push(format!("{}: {rule}", self.path));
    }
    fn tokens(&mut self, tokens: proc_macro2::TokenStream, runtime_branch: bool) {
        for token in tokens {
            match token {
                proc_macro2::TokenTree::Group(group) => self.tokens(group.stream(), runtime_branch),
                proc_macro2::TokenTree::Literal(literal) => {
                    if let Ok(value) = syn::parse_str::<syn::LitStr>(&literal.to_string()) {
                        if runtime_branch
                            && self.runtime
                            && matches!(value.value().as_str(), "claude" | "codex")
                        {
                            self.fail("runtime-name macro branch outside adapters");
                        }
                        self.visit_lit_str(&value);
                    }
                }
                _ => {}
            }
        }
    }
    fn runtime_literal(&mut self, expression: &syn::Expr) {
        if self.runtime
            && let syn::Expr::Lit(value) = expression
            && let syn::Lit::Str(value) = &value.lit
            && matches!(value.value().as_str(), "claude" | "codex")
        {
            self.fail("runtime-name branch outside adapters");
        }
    }
}
pub(crate) fn fixture(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && matches!(&attr.meta, syn::Meta::List(list) if list.tokens.to_string() == "test"))
    })
}
impl<'ast> Visit<'ast> for Check<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs = match item {
            syn::Item::Fn(v) => &v.attrs,
            syn::Item::Mod(v) => &v.attrs,
            syn::Item::Impl(v) => &v.attrs,
            syn::Item::Const(v) => &v.attrs,
            _ => {
                visit::visit_item(self, item);
                return;
            }
        };
        if !fixture(attrs) {
            visit::visit_item(self, item);
        }
    }
    fn visit_attribute(&mut self, _attr: &'ast syn::Attribute) {}
    fn visit_lit_str(&mut self, value: &'ast syn::LitStr) {
        let value = value.value();
        if self.policy
            && matches!(
                value.as_str(),
                "build"
                    | "review"
                    | "resolve"
                    | "gate"
                    | "fast"
                    | "balanced"
                    | "best"
                    | "gh"
                    | "ASSUMED"
                    | "BLOCKED"
            )
        {
            self.fail("framework policy in engine module");
        }
        if [
            "merge.mode",
            "merge.method",
            "slice.max_lines",
            "slice.stacking",
            "review.skip_below_lines",
            "review.post_as",
            "gate.command",
            "gate.every_merges",
            "gate.every_hours",
            "gate.host_tags",
            "gate.timeout_minutes",
            "labels.owner_prefix",
            "tests.allow",
            "tick.idle_minutes",
            "tick.idle_minutes_with_lanes",
            "tick.stall_hours",
            "tick.nudge_gap_minutes",
            "tick.nudge_backoff",
            "tick.nudge_gap_max_minutes",
        ]
        .iter()
        .any(|key| value.contains(key))
        {
            self.fail("default framework setting in engine");
        }
    }
    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.segments.first().is_some_and(|segment| {
            matches!(
                segment.ident.to_string().as_str(),
                "airship" | "airship_framework_default"
            )
        }) {
            self.fail("upward crate dependency");
        }
        let names = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>();
        if names.ends_with(&["process".into(), "exit".into()]) {
            self.fail("library exits process");
        }
        visit::visit_path(self, path);
    }
    fn visit_macro(&mut self, value: &'ast syn::Macro) {
        if value.path.segments.last().is_some_and(|part| {
            matches!(
                part.ident.to_string().as_str(),
                "print" | "println" | "eprint" | "eprintln"
            )
        }) {
            self.fail("library prints output");
        }
        self.tokens(value.tokens.clone(), value.path.is_ident("matches"));
        visit::visit_macro(self, value);
    }
    fn visit_expr_binary(&mut self, value: &'ast syn::ExprBinary) {
        if matches!(value.op, syn::BinOp::Eq(_) | syn::BinOp::Ne(_)) {
            self.runtime_literal(&value.left);
            self.runtime_literal(&value.right);
        }
        visit::visit_expr_binary(self, value);
    }
    fn visit_expr_match(&mut self, value: &'ast syn::ExprMatch) {
        for arm in &value.arms {
            if self.runtime
                && let syn::Pat::Lit(value) = &arm.pat
                && let syn::Lit::Str(value) = &value.lit
                && matches!(value.value().as_str(), "claude" | "codex")
            {
                self.fail("runtime-name match outside adapters");
            }
        }
        visit::visit_expr_match(self, value);
    }
}
fn scan(root: &Path, path: &Path, violations: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        if path.is_dir() {
            scan(root, &path, violations)?;
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && !path.file_name().is_some_and(|name| {
                name == "tests.rs" || name.to_string_lossy().ends_with("_tests.rs")
            })
        {
            let relative = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .to_string_lossy();
            let source = fs::read_to_string(&path)?;
            let file = syn::parse_file(&source).map_err(io::Error::other)?;
            let policy = [
                "/units/",
                "/moves/",
                "/repo/",
                "/storage/",
                "/host/",
                "/context/",
            ]
            .iter()
            .any(|part| relative.contains(part));
            let mut check = Check {
                path: &relative,
                violations: Vec::new(),
                policy,
                runtime: policy,
            };
            check.visit_file(&file);
            violations.extend(check.violations);
        }
    }
    Ok(())
}
pub fn run() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("workspace missing"))?;
    let mut violations = Vec::new();
    for module in ["airship-engine", "airship-protocol"] {
        scan(
            root,
            &root.join("crates").join(module).join("src"),
            &mut violations,
        )?;
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(violations.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn engine_policy_and_library_effects_are_rejected() -> io::Result<()> {
        let file=syn::parse_file(r#"fn f() { let x = "gate"; if x == "claude" {} println!("x"); std::process::exit(1); }"#).map_err(io::Error::other)?;
        let mut check = Check {
            path: "fixture",
            violations: Vec::new(),
            policy: true,
            runtime: true,
        };
        check.visit_file(&file);
        assert_eq!(check.violations.len(), 4);
        Ok(())
    }
    #[test]
    fn fixture_modules_are_excluded() -> io::Result<()> {
        let file = syn::parse_file(r#"#[cfg(test)] mod tests { fn f() { println!("gate"); } }"#)
            .map_err(io::Error::other)?;
        let mut check = Check {
            path: "fixture",
            violations: Vec::new(),
            policy: true,
            runtime: true,
        };
        check.visit_file(&file);
        assert!(check.violations.is_empty());
        Ok(())
    }
}
