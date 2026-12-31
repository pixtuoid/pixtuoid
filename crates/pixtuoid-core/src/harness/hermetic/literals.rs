//! The literal census: every string a decoder compares, indexes, matches or
//! holds in a const is one its source's scenario fixtures hold, one its profile
//! owes (`not_yet_literals`, or its `not_yet` / `not_yet_fields`), or an
//! exemption with its reason. `verify::verify_source` then needs each value a
//! fixture holds to arrive at its kind and pointer, and each `Exact` key in
//! some run, so a CLI that renamed either fails though every path arrives.

#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use syn::visit::Visit;

#[cfg(test)]
use super::Profile;

/// How a decoder matches a literal against what it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Match {
    /// A key or a string value equal to it.
    Exact,
    /// One that starts with it (`starts_with`, `strip_prefix`).
    Prefix,
    /// One that ends with it (`ends_with`, `strip_suffix`).
    Suffix,
    /// One that holds it (`contains`, `split_once`).
    Within,
}

impl Match {
    /// The mode a method that takes the literal reads it in.
    fn of_method(method: &str) -> Option<Self> {
        Some(match method {
            "get" | "get_mut" | "contains_key" | "remove" => Self::Exact,
            "starts_with" | "strip_prefix" => Self::Prefix,
            "ends_with" | "strip_suffix" => Self::Suffix,
            "contains" | "split_once" => Self::Within,
            _ => return None,
        })
    }
}

/// One literal a decoder reads, by the module under `src/source` it is in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Literal {
    /// The module's path under `src/source`, `/`-separated.
    pub(crate) module: String,
    /// The const, static or fn it is in.
    pub(crate) item: String,
    pub(crate) text: String,
    pub(crate) how: Match,
}

impl Literal {
    /// Whether `s`, a key or a string value, is one this literal matches.
    pub(crate) fn matches(&self, s: &str) -> bool {
        let t = self.text.as_str();
        match self.how {
            Match::Exact => s == t,
            Match::Prefix => s.starts_with(t),
            Match::Suffix => s.ends_with(t),
            Match::Within => s.contains(t),
        }
    }

    /// Whose wire it is.
    pub(crate) fn owner(&self) -> Owner {
        if let Some((_, owner)) = OWNERS.iter().find(|(m, _)| *m == self.module) {
            return *owner;
        }
        let head = self.module.split('/').next().unwrap_or_default();
        let name = crate::harness::source_of(head.trim_end_matches(".rs"));
        crate::source::registry::registered_source_names()
            .find(|s| *s == name)
            .map_or(Owner::Unowned, Owner::Source)
    }

    /// Whether it is `source`'s wire.
    pub(crate) fn is_of(&self, source: &str) -> bool {
        self.owner().sources().is_some_and(|s| s.contains(&source))
    }
}

/// Whose wire a module's literals are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    /// The source whose wire it is.
    Source(&'static str),
    /// Every source's: a helper each decoder calls.
    Every,
    /// No CLI's, and why.
    Nobody(&'static str),
    /// Neither named for a source nor in [`OWNERS`], which the census refuses.
    Unowned,
}

impl Owner {
    /// The sources whose wire it is; `None` for a module no wire reaches.
    pub(crate) fn sources(self) -> Option<Vec<&'static str>> {
        match self {
            Self::Source(s) => Some(vec![s]),
            Self::Every => Some(crate::source::registry::registered_source_names().collect()),
            Self::Nobody(_) | Self::Unowned => None,
        }
    }
}

/// Each module not named for its source, by its path under `src/source`.
const OWNERS: &[(&str, Owner)] = &[
    ("cc_probe.rs", Owner::Source("claude-code")),
    ("decoder.rs", Owner::Every),
    ("mod.rs", Owner::Every),
    ("admit.rs", Owner::Nobody(PATH_AXIS)),
    ("jsonl/mod.rs", Owner::Nobody(PATH_AXIS)),
    ("jsonl/health.rs", Owner::Nobody(PATH_AXIS)),
    ("jsonl/liveness.rs", Owner::Nobody(PATH_AXIS)),
    ("jsonl/walk.rs", Owner::Nobody(PATH_AXIS)),
    ("drift.rs", Owner::Nobody("the breadcrumb's own log fields")),
    ("hook/mod.rs", Owner::Nobody(OUR_SHIM)),
    ("hook/router.rs", Owner::Nobody(OUR_SHIM)),
    ("hook/unix.rs", Owner::Nobody(OUR_SHIM)),
    ("hook/windows.rs", Owner::Nobody(OUR_SHIM)),
    ("hook/pid_watch.rs", Owner::Nobody(OUR_SHIM)),
    ("hook/relay.rs", Owner::Nobody(OUR_SHIM)),
];

/// Why a path or environment name needs no fixture.
pub(crate) const PATH_AXIS: &str = "the transcript tree's resolver axis (#880)";
/// Why our own shim's names need none: no upstream renames them.
const OUR_SHIM: &str = "our shim's transport and stamps";

/// The decoder modules' root.
fn source_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/source")
}

/// The text of each [`Match::Exact`] literal `source`'s own modules read, not
/// a helper every decoder shares.
///
/// # Errors
///
/// If [`population`] fails.
pub(crate) fn own_exact(source: &str) -> std::io::Result<BTreeSet<String>> {
    Ok(population()?
        .iter()
        .filter(|l| l.how == Match::Exact && matches!(l.owner(), Owner::Source(s) if s == source))
        .map(|l| l.text.clone())
        .collect())
}

/// Every literal the modules under `src/source` read, walked from `mod.rs`
/// through each `mod` they declare, whatever its platform or feature cfg;
/// test-only items skipped. Walked once per process, as a run judges each of
/// its sources against it.
///
/// # Errors
///
/// If a module cannot be read or does not parse.
pub(crate) fn population() -> std::io::Result<&'static BTreeSet<Literal>> {
    static POPULATION: OnceLock<BTreeSet<Literal>> = OnceLock::new();
    if let Some(population) = POPULATION.get() {
        return Ok(population);
    }
    let walked = walk()?;
    Ok(POPULATION.get_or_init(|| walked))
}

fn walk() -> std::io::Result<BTreeSet<Literal>> {
    let root = source_root();
    let mut out = BTreeSet::new();
    let mut pending = vec![root.join("mod.rs")];
    while let Some(path) = pending.pop() {
        let module = crate::harness::slashed_under(&root, &path)?;
        let file = syn::parse_file(&std::fs::read_to_string(&path)?).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{module}: {e}"))
        })?;
        // `foo.rs`'s children live in `foo/`, `mod.rs`'s beside it.
        let dir = if path.file_name().is_some_and(|n| n == "mod.rs") {
            path.parent().map(Path::to_path_buf).unwrap_or_default()
        } else {
            path.with_extension("")
        };
        for item in &file.items {
            if let syn::Item::Mod(m) = item
                && m.content.is_none()
                && !is_test(&m.attrs)
            {
                let name = m.ident.to_string();
                let flat = dir.join(format!("{name}.rs"));
                pending.push(if flat.exists() {
                    flat
                } else {
                    dir.join(name).join("mod.rs")
                });
            }
        }
        out.extend(collect(&module, &file));
    }
    Ok(out)
}

/// Whether `ty` is a source's registry row, which holds nothing read off the
/// wire: its id, label and pin are ours, a profiled row's version probe is one
/// the hermetic run calls, and its home variable is a resolver axis
/// ([`PATH_AXIS`]).
fn is_roster_row(ty: &syn::Type) -> bool {
    is_named(ty, "SourceDescriptor")
}

/// Whether `ty` is a source's `Tools`, whose `asking` and `dispatch` names alone
/// decide what a line decodes to. The others decide how a call is shown: a rename
/// shows the default hue or the bare tool.
fn is_tools(ty: &syn::Type) -> bool {
    is_named(ty, "Tools")
}

fn is_named(ty: &syn::Type, name: &str) -> bool {
    matches!(ty, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == name))
}

/// Whether `attrs` hold a `cfg` only a test build meets: `test`, or an
/// `all(..)` that requires it. `any(test, ..)` is not: the harness compiles it.
fn is_test(attrs: &[syn::Attribute]) -> bool {
    fn requires_test(m: &syn::Meta) -> bool {
        match m {
            syn::Meta::Path(p) => p.is_ident("test"),
            syn::Meta::List(l) if l.path.is_ident("all") => l
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .is_ok_and(|ms| ms.iter().any(requires_test)),
            _ => false,
        }
    }
    attrs.iter().any(|a| {
        a.path().is_ident("cfg") && a.parse_args::<syn::Meta>().is_ok_and(|m| requires_test(&m))
    })
}

/// The literals `file`, the module `module`, reads, each in the mode
/// [`Collect::resolve`] gives it.
pub(crate) fn collect(module: &str, file: &syn::File) -> BTreeSet<Literal> {
    let mut c = Collect {
        module: module.to_owned(),
        item: String::new(),
        out: BTreeSet::new(),
        uses: BTreeSet::new(),
        bound: Vec::new(),
        inline: Vec::new(),
    };
    c.visit_file(file);
    c.resolve()
}

/// What the census matches one accessor's calls by.
struct KeyReader {
    name: &'static str,
    /// How many arguments it takes: a namesake of another arity is some other
    /// function.
    arity: usize,
    /// Which of them is the key.
    key_index: usize,
}

/// Each accessor from one row, which also pins its name to its `decoder`
/// function at the signature given, so a renamed or reshaped accessor breaks
/// this build on the row its key's index sits on, instead of leaving the census
/// matching a stale name or arity.
macro_rules! key_readers {
    ($($reader:ident: fn($($arg:ty),*) -> $found:ty, key_index = $key_index:literal;)*) => {{
        $(let _: fn($($arg),*) -> $found = crate::source::decoder::$reader;)*
        [$(KeyReader {
            name: stringify!($reader),
            arity: [$(stringify!($arg)),*].len(),
            key_index: $key_index,
        }),*]
    }};
}

/// The accessors a decoder reads a required key through.
const KEY_READERS: [KeyReader; 2] = {
    type Read = fn(&'static str) -> Option<()>;
    type Found = crate::source::decoder::DecodeResult<()>;
    key_readers!(
        required: fn(&str, &str, &'static str, Read) -> Option<()>, key_index = 2;
        required_or_err: fn(&str, Option<&str>, &'static str, Read) -> Found, key_index = 2;
    )
};

struct Collect {
    module: String,
    item: String,
    out: BTreeSet<Literal>,
    /// Each const or inline array a method reads in a mode other than
    /// [`Match::Exact`].
    uses: BTreeSet<(String, Match)>,
    /// Closure parameters bound to the const or inline array whose members
    /// they iterate.
    bound: Vec<(String, String)>,
    /// Each inline array a method chain iterates (`[..].iter()`), as its
    /// `[..]#n` name, the item it sits in and its string members.
    inline: Vec<(String, String, Vec<String>)>,
}

impl Collect {
    /// Each const's and inline array's string members in every mode `uses`
    /// holds for them, else [`Match::Exact`]; every other literal as the walk
    /// added it.
    fn resolve(mut self) -> BTreeSet<Literal> {
        let modes = |uses: &BTreeSet<(String, Match)>, of: &str| {
            let m: Vec<Match> = uses
                .iter()
                .filter(|(t, _)| t == of)
                .map(|(_, how)| *how)
                .collect();
            if m.is_empty() { vec![Match::Exact] } else { m }
        };
        let targets: BTreeSet<String> = self.uses.iter().map(|(t, _)| t.clone()).collect();
        for name in targets {
            let members: Vec<Literal> = self
                .out
                .iter()
                .filter(|l| l.item == name && l.how == Match::Exact)
                .cloned()
                .collect();
            for l in members {
                self.out.remove(&l);
                for how in modes(&self.uses, &name) {
                    self.out.insert(Literal { how, ..l.clone() });
                }
            }
        }
        for (name, item, texts) in std::mem::take(&mut self.inline) {
            self.item = item;
            for how in modes(&self.uses, &name) {
                for text in &texts {
                    self.add(text.clone(), how);
                }
            }
        }
        self.out
    }

    fn add(&mut self, text: String, how: Match) {
        // A source's own id is ours, stamped by our shim: no upstream renames it.
        if !text.is_empty()
            && !crate::source::registry::registered_source_names().any(|s| s == text)
        {
            self.out.insert(Literal {
                module: self.module.clone(),
                item: self.item.clone(),
                text,
                how,
            });
        }
    }

    /// Visit `f` as the item `name`.
    fn within(&mut self, name: String, f: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.item, name);
        f(self);
        self.item = outer;
    }

    /// The literal `e` is, through `Some(..)`, `&..`, `*..` and parentheses.
    fn lit(e: &syn::Expr) -> Option<String> {
        match e {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => Some(s.value()),
            syn::Expr::Reference(r) => Self::lit(&r.expr),
            syn::Expr::Paren(p) => Self::lit(&p.expr),
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => Self::lit(&u.expr),
            syn::Expr::Call(c)
                if c.args.len() == 1
                    && matches!(&*c.func, syn::Expr::Path(p) if p.path.is_ident("Some")) =>
            {
                Self::lit(&c.args[0])
            }
            _ => None,
        }
    }

    /// The const `e` names, directly or through a closure parameter bound to
    /// one.
    fn const_of(&self, e: &syn::Expr) -> Option<String> {
        let e = match e {
            syn::Expr::Reference(r) => &*r.expr,
            e => e,
        };
        let syn::Expr::Path(p) = e else { return None };
        let name = p.path.get_ident()?.to_string();
        if let Some((_, c)) = self.bound.iter().rev().find(|(param, _)| *param == name) {
            return Some(c.clone());
        }
        is_const_ident(&name).then_some(name)
    }

    /// Every string literal `e` holds, for a const's value.
    fn lits_in(&mut self, e: &syn::Expr) {
        struct All<'b>(&'b mut Collect);
        impl<'ast> Visit<'ast> for All<'_> {
            fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
                self.0.add(s.value(), Match::Exact);
            }
        }
        All(self).visit_expr(e);
    }

    /// The names `tools`, an [`is_tools`] const's value, lists that decide what a
    /// line decodes to.
    fn decisive_in(&mut self, tools: &syn::Expr) {
        let syn::Expr::Struct(tools) = tools else {
            return;
        };
        for f in &tools.fields {
            if matches!(&f.member, syn::Member::Named(n) if n == "asking" || n == "dispatch") {
                self.lits_in(&f.expr);
            }
        }
    }
}

impl<'ast> Visit<'ast> for Collect {
    fn visit_item(&mut self, i: &'ast syn::Item) {
        let attrs = match i {
            syn::Item::Const(c) => &c.attrs,
            syn::Item::Fn(f) => &f.attrs,
            syn::Item::Mod(m) => &m.attrs,
            syn::Item::Impl(m) => &m.attrs,
            syn::Item::Static(s) => &s.attrs,
            _ => return syn::visit::visit_item(self, i),
        };
        if !is_test(attrs) {
            syn::visit::visit_item(self, i);
        }
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if !is_test(&f.attrs) {
            self.within(f.sig.ident.to_string(), |v| {
                syn::visit::visit_impl_item_fn(v, f);
            });
        }
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.within(f.sig.ident.to_string(), |v| syn::visit::visit_item_fn(v, f));
    }

    fn visit_item_const(&mut self, c: &'ast syn::ItemConst) {
        self.within(c.ident.to_string(), |v| {
            if is_tools(&c.ty) {
                v.decisive_in(&c.expr);
            } else if !is_roster_row(&c.ty) {
                v.lits_in(&c.expr);
            }
        });
    }

    fn visit_item_static(&mut self, s: &'ast syn::ItemStatic) {
        self.within(s.ident.to_string(), |v| v.lits_in(&s.expr));
    }

    fn visit_expr_binary(&mut self, b: &'ast syn::ExprBinary) {
        if matches!(b.op, syn::BinOp::Eq(_) | syn::BinOp::Ne(_)) {
            for side in [&*b.left, &*b.right] {
                if let Some(s) = Self::lit(side) {
                    self.add(s, Match::Exact);
                }
            }
        }
        syn::visit::visit_expr_binary(self, b);
    }

    fn visit_expr_index(&mut self, i: &'ast syn::ExprIndex) {
        if let Some(s) = Self::lit(&i.index) {
            self.add(s, Match::Exact);
        }
        syn::visit::visit_expr_index(self, i);
    }

    /// A string a local accessor takes (`field(obj, "id")`, a closure's
    /// `n("inputTokens")`) is a key it reads, and so is a required key's
    /// ([`KEY_READERS`]) whatever path names its reader. Another path call's is
    /// not: a breadcrumb (`drift::missing_field`) or an error only repeats the key.
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let syn::Expr::Path(p) = &*c.func {
            let reader = p.path.segments.last().and_then(|s| {
                KEY_READERS
                    .iter()
                    .find(|r| s.ident == r.name && c.args.len() == r.arity)
            });
            if let Some(reader) = reader {
                if let Some(s) = c.args.iter().nth(reader.key_index).and_then(Self::lit) {
                    self.add(s, Match::Exact);
                }
            } else if p.path.get_ident().is_some_and(|i| i != "Some") {
                for arg in &c.args {
                    if let Some(s) = Self::lit(arg) {
                        self.add(s, Match::Exact);
                    }
                }
            }
        }
        syn::visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        let method = m.method.to_string();
        if let Some(how) = Match::of_method(&method)
            && let Some(first) = m.args.first()
        {
            if let Some(s) = Self::lit(first) {
                self.add(s, how);
            } else if how != Match::Exact
                && let Some(c) = self.const_of(first)
            {
                self.uses.insert((c, how));
            }
        }
        if matches!(method.as_str(), "pointer" | "pointer_mut")
            && let Some(s) = m.args.first().and_then(Self::lit)
        {
            for seg in s.split('/') {
                self.add(seg.to_owned(), Match::Exact);
            }
        }
        // `ROLES.iter().any(|r| s.ends_with(r))`: `r` stands for each member,
        // and so it does for an inline array's (`["a", "b"].iter()`).
        let iterated = match &*m.receiver {
            syn::Expr::MethodCall(inner) if inner.method == "iter" => match &*inner.receiver {
                syn::Expr::Array(a) => {
                    let name = format!("[..]#{}", self.inline.len());
                    let texts = a.elems.iter().filter_map(Self::lit).collect();
                    self.inline.push((name.clone(), self.item.clone(), texts));
                    Some(name)
                }
                r => self.const_of(r),
            },
            _ => None,
        };
        self.visit_expr(&m.receiver);
        for arg in &m.args {
            let param = match (arg, &iterated) {
                (syn::Expr::Closure(c), Some(target)) => match c.inputs.first() {
                    Some(syn::Pat::Ident(p)) => Some((p.ident.to_string(), target.clone())),
                    _ => None,
                },
                _ => None,
            };
            let pushed = param.is_some();
            self.bound.extend(param);
            self.visit_expr(arg);
            if pushed {
                self.bound.pop();
            }
        }
    }

    fn visit_pat(&mut self, p: &'ast syn::Pat) {
        if let syn::Pat::Lit(syn::ExprLit {
            lit: syn::Lit::Str(s),
            ..
        }) = p
        {
            self.add(s.value(), Match::Exact);
        }
        syn::visit::visit_pat(self, p);
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        // `matches!(expr, pat)`: its pattern is a dispatch like a match arm's.
        if m.path.is_ident("matches") {
            let parsed = m.parse_body_with(|input: syn::parse::ParseStream<'_>| {
                let e: syn::Expr = input.parse()?;
                input.parse::<syn::Token![,]>()?;
                let p = syn::Pat::parse_multi_with_leading_vert(input)?;
                // A guard or a trailing comma: not a pattern.
                input.step(|c| {
                    let mut rest = *c;
                    while let Some((_, next)) = rest.token_tree() {
                        rest = next;
                    }
                    Ok(((), rest))
                })?;
                Ok((e, p))
            });
            if let Ok((e, p)) = parsed {
                self.visit_expr(&e);
                self.visit_pat(&p);
            }
        } else if let Ok(args) = m.parse_body_with(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
        ) {
            // `Ok(vec![..])` and its kin: their arguments are code like any
            // other. A logging or format macro's message sits in no read.
            for arg in &args {
                self.visit_expr(arg);
            }
        }
    }
}

/// What one source owes at rest, as its profile's three lists say.
#[cfg(test)]
struct Owing<'a> {
    source: &'a str,
    literals: &'a [&'a str],
    hooks: &'a [&'a str],
    fields: &'a [(&'a str, &'a str)],
}

#[cfg(test)]
impl<'a> Owing<'a> {
    fn of(p: &'a Profile) -> Self {
        Self {
            source: p.source,
            literals: p.not_yet_literals,
            hooks: p.not_yet,
            fields: p.not_yet_fields,
        }
    }

    /// Whether any of the three lists owes `text`.
    fn owes(&self, text: &str) -> bool {
        self.literals.contains(&text) || self.elsewhere(text)
    }

    /// Whether `not_yet` or `not_yet_fields` owes `text`, each census of which
    /// shrinks its own list.
    fn elsewhere(&self, text: &str) -> bool {
        self.hooks.iter().any(|h| one_hook(h, text))
            || self.fields.iter().any(|(kind, path)| {
                kind.split_once(':').is_some_and(|(_, k)| k == text)
                    || path.split('/').any(|s| s == text)
            })
    }
}

/// Whether `a` and `b` name one hook in two spellings: `not_yet`'s
/// (`PostToolUseFailure`) and a decoder's wire one (`post_tool_use_failure`).
#[cfg(test)]
fn one_hook(a: &str, b: &str) -> bool {
    let spelled = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    spelled(a) == spelled(b)
}

/// Whether `s` is spelled as a const is (`SCREAMING_SNAKE`).
fn is_const_ident(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
}

/// What a `syn::File`'s `fn name` dispatches on in its first `match on`: the
/// consts its arms name, and any string literal an arm or its guard spells.
#[cfg(test)]
fn dispatch_arms(file: &syn::File, name: &str, on: &str) -> (BTreeSet<String>, Vec<String>) {
    struct Arms<'n> {
        on: &'n str,
        consts: BTreeSet<String>,
        bare: Vec<String>,
        found: bool,
    }
    impl<'ast> Visit<'ast> for Arms<'_> {
        fn visit_expr_match(&mut self, m: &'ast syn::ExprMatch) {
            let scrutinee = matches!(&*m.expr, syn::Expr::Path(p) if p.path.is_ident(self.on));
            if !scrutinee || std::mem::replace(&mut self.found, true) {
                return syn::visit::visit_expr_match(self, m);
            }
            for arm in &m.arms {
                struct Pats<'b, 'n>(&'b mut Arms<'n>);
                impl<'ast> Visit<'ast> for Pats<'_, '_> {
                    fn visit_pat_ident(&mut self, p: &'ast syn::PatIdent) {
                        self.0.consts.insert(p.ident.to_string());
                    }
                    fn visit_expr_path(&mut self, p: &'ast syn::ExprPath) {
                        if let Some(i) = p.path.get_ident() {
                            self.0.consts.insert(i.to_string());
                        }
                    }
                    fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
                        self.0.bare.push(s.value());
                    }
                }
                // The pattern holds its guard, whose literal is a bare one too.
                Pats(self).visit_pat(&arm.pat);
            }
        }
    }
    let f = file
        .items
        .iter()
        .find_map(|i| match i {
            syn::Item::Fn(f) if f.sig.ident == name => Some(f),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no fn {name}"));
    let mut arms = Arms {
        on,
        consts: BTreeSet::new(),
        bare: Vec::new(),
        found: false,
    };
    arms.visit_block(&f.block);
    arms.consts.retain(|c| is_const_ident(c));
    (arms.consts, arms.bare)
}

/// The const idents `file`'s `const name` lists.
#[cfg(test)]
fn listed(file: &syn::File, name: &str) -> BTreeSet<String> {
    struct Idents(BTreeSet<String>);
    impl<'ast> Visit<'ast> for Idents {
        fn visit_expr_path(&mut self, p: &'ast syn::ExprPath) {
            if let Some(i) = p.path.get_ident() {
                self.0.insert(i.to_string());
            }
        }
    }
    let c = file
        .items
        .iter()
        .find_map(|i| match i {
            syn::Item::Const(c) if c.ident == name => Some(c),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no const {name}"));
    let mut ids = Idents(BTreeSet::new());
    ids.visit_expr(&c.expr);
    ids.0
}

/// One literal a fixture need not hold, as its module, what it names and why.
#[cfg(test)]
pub(crate) struct Exempt {
    module: &'static str,
    key: Key,
    why: &'static str,
}

/// What an [`Exempt`] row excuses.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    /// One literal.
    Literal(&'static str),
    /// One literal on the item and arm of `of`, which a fixture must hold or
    /// a list owe.
    Sibling {
        text: &'static str,
        of: &'static str,
    },
    /// Every literal an item holds that no fixture does.
    Item(&'static str),
}

/// Every problem with the census at rest, over `population` and each source's
/// `held` keys and values: a literal no fixture holds, owed or exempted; a
/// `not_yet_literals` entry a fixture holds, no decoder reads, or another list
/// owes; an [`Exempt`] row that excuses nothing or whose sibling nothing
/// holds or owes; and a module with no owner.
#[cfg(test)]
fn problems(
    population: &BTreeSet<Literal>,
    held: &BTreeMap<&str, BTreeSet<String>>,
    owing: &[Owing<'_>],
    exempt: &[Exempt],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut excused = BTreeSet::new();
    let mut read_owed = BTreeSet::new();
    let holds = |source: &str, l: &Literal| {
        held.get(source)
            .is_some_and(|t| t.iter().any(|s| l.matches(s)))
    };
    for l in population {
        let owner = l.owner();
        if owner == Owner::Unowned {
            out.push(format!("{}: a module with no owner (`OWNERS`)", l.module));
            continue;
        }
        let Some(sources) = owner.sources() else {
            continue;
        };
        let mine: Vec<&Owing<'_>> = owing
            .iter()
            .filter(|o| sources.contains(&o.source))
            .collect();
        for o in &mine {
            if o.literals.contains(&l.text.as_str()) {
                read_owed.insert((o.source, l.text.clone()));
                if holds(o.source, l) {
                    out.push(format!(
                        "{}: `{}` is in a fixture: it leaves not_yet_literals",
                        o.source, l.text
                    ));
                }
            }
        }
        if sources.iter().any(|s| holds(s, l)) {
            continue;
        }
        let row = exempt.iter().find(|e| {
            e.module == l.module
                && match e.key {
                    Key::Literal(t) | Key::Sibling { text: t, .. } => t == l.text,
                    Key::Item(i) => i == l.item,
                }
        });
        if let Some(e) = row {
            excused.insert((e.module, e.key));
        }
        if let Some(Key::Sibling { of, .. }) = row.map(|e| e.key) {
            let warranted = population.iter().any(|w| {
                w.module == l.module
                    && w.item == l.item
                    && w.text == of
                    && (sources.iter().any(|s| holds(s, w)) || mine.iter().any(|o| o.owes(of)))
            });
            if !warranted {
                out.push(format!(
                    "{} {}: `{}` is exempt as a sibling of `{of}`, which no fixture of {} \
                     holds there and no list owes",
                    l.module,
                    l.item,
                    l.text,
                    sources.join("/")
                ));
            }
        }
        let owed = mine.iter().any(|o| o.owes(&l.text));
        if !owed && row.is_none() {
            out.push(format!(
                "{} {}: `{}` ({:?}) is in no fixture of {}: record a scenario that \
                 reaches it, owe it in not_yet_literals, or exempt it",
                l.module,
                l.item,
                l.text,
                l.how,
                sources.join("/")
            ));
        }
    }
    for o in owing {
        for owed in o.literals {
            if o.elsewhere(owed) {
                out.push(format!(
                    "{}: not_yet_literals names `{owed}`, which another owed list owes",
                    o.source
                ));
            } else if !read_owed.contains(&(o.source, (*owed).to_owned())) {
                out.push(format!(
                    "{}: not_yet_literals names `{owed}`, which no decoder of it reads",
                    o.source
                ));
            }
        }
    }
    for e in exempt {
        if !excused.contains(&(e.module, e.key)) {
            out.push(format!(
                "{}: the exemption of {:?} ({}) excuses no literal a fixture lacks",
                e.module, e.key, e.why
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::hermetic::PROFILES;

    /// Why a value an arm matches only to decode it to nothing needs no
    /// fixture: a rename breadcrumbs, and no state hangs on it.
    const IGNORE_ARM: &str = "an ignore arm: it decodes to nothing either way";
    // The loss list the owner signed on 2026-10-19 ("全部签字"): a literal no
    // scenario can reach, each for the reason its const names. A scenario that
    // does reach one makes its row excuse nothing, which the census refuses.
    const LOSS_SIBLING: &str =
        "loss list: a sibling on one arm of a name a scenario reaches or its profile owes";
    /// Why agy's input steps need none: their line decodes to nothing, so
    /// nothing of it stays, and renamed, one only ends a call no step began.
    const AG_INPUT_STEP: &str = "an agy input step: its line decodes to nothing either way";
    /// Why a tag or value inside a notice's header line needs no fixture of
    /// its own: the recorded line holds it framed, which no leaf matches, and
    /// the drive whose child the notice ends proves it.
    const NOTICE_HEADER: &str = "a notice header's tag or value, framed in its recorded line";
    /// Why a notice status no recording holds needs no fixture: framed in its
    /// header line, no leaf could pay it if one did.
    const NOTICE_UNREACHED: &str = "a notice status no script reaches, framed in its line";
    /// Why the header lines a notice may hold before its status need none.
    const NOTICE_SKIPPED: &str =
        "a notice header line the parse skips, which the strip drops from every recording";
    /// Why a literal the tail scan reads needs no fixture.
    const TAIL_READ: &str = "read off the tail, outside the decode the strip probes, \
         so no fixture keeps it";
    /// Why the semantic dispatch detector needs none: a recorded dispatch is
    /// also known by its name, so only one upstream renamed needs the field.
    const RENAMED_DISPATCH: &str =
        "the semantic dispatch detector, which a named dispatch never needs";
    /// Why the head of codex's reviewer needs no fixture: a renamed one is
    /// admitted, and `auto-review`'s live run then decodes to a second agent.
    const REFUSED_HEAD: &str = "the head of a rollout the walk refuses, so no capture holds it";
    const GROK_SESSION_RECORD: &str = "grok's session record, which no capture records";

    const fn item(module: &'static str, name: &'static str, why: &'static str) -> Exempt {
        Exempt {
            module,
            key: Key::Item(name),
            why,
        }
    }

    const fn literal(module: &'static str, text: &'static str, why: &'static str) -> Exempt {
        Exempt {
            module,
            key: Key::Literal(text),
            why,
        }
    }

    const fn sibling(module: &'static str, text: &'static str, of: &'static str) -> Exempt {
        Exempt {
            module,
            key: Key::Sibling { text, of },
            why: LOSS_SIBLING,
        }
    }

    const EXEMPT: &[Exempt] = &[
        item("antigravity.rs", "CLI_APP_DATA_DIR", PATH_AXIS),
        item("antigravity.rs", "TRANSCRIPT", PATH_AXIS),
        item("cc_probe.rs", "cc_sessions_dir", PATH_AXIS),
        item("cc_probe.rs", "scan", PATH_AXIS),
        item(
            "cc_probe.rs",
            "parse_registry_entry",
            "CC's session registry file, which no capture records",
        ),
        item("claude_code.rs", "WORKFLOW_JOURNAL", PATH_AXIS),
        item("claude_code.rs", "HOME_ENV", PATH_AXIS),
        item("claude_code.rs", "SUBAGENT_STEM", PATH_AXIS),
        item("claude_code.rs", "META_SUFFIX", PATH_AXIS),
        literal("claude_code.rs", "completed", NOTICE_HEADER),
        literal("claude_code.rs", "task-id", NOTICE_HEADER),
        literal("claude_code.rs", "</", NOTICE_HEADER),
        literal("claude_code.rs", "<task-notification>", NOTICE_HEADER),
        literal("claude_code.rs", "killed", NOTICE_UNREACHED),
        literal("claude_code.rs", "stopped", NOTICE_UNREACHED),
        item("claude_code.rs", "NOTICE_OPTIONAL", NOTICE_SKIPPED),
        item("claude_code.rs", "ACTIVITY_TYPES", TAIL_READ),
        literal(
            "claude_code.rs",
            "<synthetic>",
            "CC's placeholder model: a rename shows a cosmetic label until a real model arrives",
        ),
        literal(
            "claude_code.rs",
            "cursor_version",
            "a cross-fired payload's key (`claude_code::cross_fired`), whose senders no \
             profile drives",
        ),
        literal("claude_code.rs", "idle_prompt", IGNORE_ARM),
        literal("claude_code.rs", "auth_success", IGNORE_ARM),
        literal("claude_code.rs", "auth_storage_failure", IGNORE_ARM),
        literal("claude_code.rs", "elicitation_complete", IGNORE_ARM),
        literal("claude_code.rs", "agent_completed", IGNORE_ARM),
        literal("claude_code.rs", "quota_auto_resume_fired", IGNORE_ARM),
        literal("claude_code.rs", "quota_auto_resume_disabled", IGNORE_ARM),
        literal("claude_code.rs", "plugin_notification", IGNORE_ARM),
        item(
            "codewhale.rs",
            "DELEGATING_ACTIONS",
            "an agent call naming one decodes as one naming none, so the strip blanks it",
        ),
        item("copilot.rs", "classify_path", PATH_AXIS),
        literal(
            "copilot.rs",
            "checkpoint",
            "a replay head, which a journal gets only from a rotation threshold set by \
             `COPILOT_SESSION_EVENT_LOG_ROTATION_BYTES` (1.0.117's \
             `package/prebuilds/<platform>/runtime.node`, beside \"Invalid session journal \
             rotation threshold; rotation is disabled\"; neither `cli-main.js` nor \
             `changelog.json` names it), which no scenario sets",
        ),
        item("copilot.rs", "HOME_ENV", PATH_AXIS),
        literal("decoder.rs", "subagent_type", RENAMED_DISPATCH),
        item(
            "decoder.rs",
            "UNNAMED_TOOL",
            "our name for a tool its line doesn't name, which no wire holds",
        ),
        item("decoder.rs", "SUBAGENTS_DIR", PATH_AXIS),
        item("codex.rs", "HOME_ENV", PATH_AXIS),
        item("codex/native.rs", "SESSIONS_DIR", PATH_AXIS),
        item("codex/native.rs", "is_rollout_filename", PATH_AXIS),
        item("codex.rs", "REVIEWER", REFUSED_HEAD),
        item("codex.rs", "codex_head", REFUSED_HEAD),
        item(
            "codex/native.rs",
            "shared_app_servers",
            "Codex's record of its shared app-server, which no capture records",
        ),
        item("grok.rs", "classify_path", PATH_AXIS),
        item("grok.rs", "AGENT_HOST_DIR", PATH_AXIS),
        item("grok.rs", "PROJECTS_DIR", PATH_AXIS),
        item("grok.rs", "TRANSCRIPTS_DIR", PATH_AXIS),
        item("grok.rs", "HOME_ENV", PATH_AXIS),
        item("grok.rs", "SESSIONS_DIR", GROK_SESSION_RECORD),
        item("grok.rs", "SESSION_RECORD", GROK_SESSION_RECORD),
        item("grok.rs", "grok_cwd_from_path", GROK_SESSION_RECORD),
        literal("grok.rs", "task_complete", IGNORE_ARM),
        item("hermes.rs", "resolve_hermes_home", PATH_AXIS),
        item("hermes.rs", "active_profile_home", PATH_AXIS),
        item("hermes.rs", "PROFILES_DIR", PATH_AXIS),
        item("hermes.rs", "HOME_ENV", PATH_AXIS),
        item("hermes.rs", "LOCAL_APP_DATA", PATH_AXIS),
        item(
            "kimi.rs",
            "MAIN_AGENT",
            "an event naming it decodes as one naming none, so the strip blanks it",
        ),
        item("omp.rs", "classify_path", PATH_AXIS),
        item("omp.rs", "AGENT_DIR_ENV", PATH_AXIS),
        item("omp.rs", "AGENT_SUBDIR", PATH_AXIS),
        item("omp.rs", "EXTENSIONS_SUBDIR", PATH_AXIS),
        item("omp.rs", "PROFILES_SUBDIR", PATH_AXIS),
        item("omp.rs", "SESSIONS_SUBDIR", PATH_AXIS),
        item("omp.rs", "normalize_profile_name", PATH_AXIS),
        item("omp.rs", "with_omp_dotenv", PATH_AXIS),
        item("omp.rs", "from_process", PATH_AXIS),
        item("omp.rs", "parse_omp_env_file", PATH_AXIS),
        sibling("dsh.rs", "subagent_fork", "subagent"),
        sibling("reasonix.rs", "locate", "explore"),
        sibling("reasonix.rs", "research", "explore"),
        sibling("reasonix.rs", "review", "explore"),
        sibling("reasonix.rs", "security_review", "explore"),
        sibling("antigravity.rs", "ask_permission", "ask_question"),
        literal("antigravity.rs", "CONVERSATION_HISTORY", AG_INPUT_STEP),
        literal("antigravity.rs", "USER_INPUT", AG_INPUT_STEP),
    ];

    /// Each profile's scenario-fixture keys and values.
    fn held() -> BTreeMap<&'static str, BTreeSet<String>> {
        PROFILES
            .iter()
            .map(|p| {
                let reads = super::super::verify::scenario_reads(p, p.scenarios.iter())
                    .expect("the fixtures read");
                (p.source, reads.keys_and_values())
            })
            .collect()
    }

    #[test]
    fn every_literal_a_decoder_reads_is_recorded_owed_or_exempt() {
        let owing: Vec<Owing<'_>> = PROFILES.iter().map(Owing::of).collect();
        let found = problems(
            population().expect("the decoders parse"),
            &held(),
            &owing,
            EXEMPT,
        );
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    fn lit(module: &str, item: &str, text: &str) -> Literal {
        Literal {
            module: module.into(),
            item: item.into(),
            text: text.into(),
            how: Match::Exact,
        }
    }

    /// The census of `population` against codex owing `owed` literals alone,
    /// its fixtures holding `held`.
    fn census(
        population: &[Literal],
        held: &[&str],
        owed: &[&str],
        exempt: &[Exempt],
    ) -> Vec<String> {
        let held = BTreeMap::from([("codex", held.iter().map(|s| (*s).to_owned()).collect())]);
        let owing = Owing {
            source: "codex",
            literals: owed,
            hooks: &[],
            fields: &[],
        };
        problems(
            &population.iter().cloned().collect(),
            &held,
            &[owing],
            exempt,
        )
    }

    #[test]
    fn a_literal_no_fixture_holds_and_nothing_owes_is_a_problem() {
        let found = census(&[lit("codex.rs", "decode", "turn_renamed")], &[], &[], &[]);
        assert!(
            found.iter().any(|f| f.contains("`turn_renamed`")),
            "{found:?}"
        );
        let held = census(
            &[lit("codex.rs", "decode", "turn_renamed")],
            &["turn_renamed"],
            &[],
            &[],
        );
        assert!(
            !held.iter().any(|f| f.contains("`turn_renamed`")),
            "{held:?}"
        );
    }

    #[test]
    fn an_owed_literal_a_fixture_holds_leaves_the_list() {
        let owed = "turn_renamed";
        let found = census(&[lit("codex.rs", "decode", owed)], &[owed], &[owed], &[]);
        assert!(
            found.iter().any(|f| f.contains("leaves not_yet_literals")),
            "{found:?}"
        );
    }

    #[test]
    fn an_owed_literal_no_decoder_reads_is_stale() {
        let found = census(&[], &[], &["turn_renamed"], &[]);
        assert!(
            found.iter().any(|f| f.contains("no decoder of it reads")),
            "{found:?}"
        );
    }

    #[test]
    fn an_exemption_that_excuses_nothing_is_stale() {
        let row = [literal("codex.rs", "gone", "test")];
        let found = census(&[], &[], &[], &row);
        assert!(
            found.iter().any(|f| f.contains("excuses no literal")),
            "{found:?}"
        );
    }

    #[test]
    fn a_literal_owed_twice_is_refused_and_one_owed_elsewhere_is_owed() {
        let owing = |literals: &'static [&'static str]| Owing {
            source: "codex",
            literals,
            hooks: &["StopFailure"],
            fields: &[("tx:event_msg", "/payload/turn_renamed")],
        };
        let held = BTreeMap::from([("codex", BTreeSet::new())]);
        let run = |o: Owing<'_>, population: &[Literal]| {
            problems(&population.iter().cloned().collect(), &held, &[o], &[])
        };
        let twice = run(
            owing(&["stop_failure"]),
            &[lit("codex.rs", "decode", "stop_failure")],
        );
        assert!(
            twice
                .iter()
                .any(|f| f.contains("which another owed list owes")),
            "{twice:?}"
        );
        let once = run(owing(&[]), &[lit("codex.rs", "decode", "turn_renamed")]);
        assert!(
            once.is_empty(),
            "a field owed elsewhere owes its literal: {once:?}"
        );
    }

    #[test]
    fn a_sibling_exemption_needs_its_arm_held_or_owed() {
        let row = [sibling("codex.rs", "a_sibling", "the_arm")];
        let refused = |held: &[&str], owed: &[&str], arm_item: &str| {
            let population = [
                lit("codex.rs", "decode", "a_sibling"),
                lit("codex.rs", arm_item, "the_arm"),
            ];
            census(&population, held, owed, &row)
                .iter()
                .any(|f| f.contains("exempt as a sibling of `the_arm`"))
        };
        assert!(refused(&[], &[], "decode"));
        assert!(!refused(&["the_arm"], &[], "decode"));
        assert!(!refused(&[], &["the_arm"], "decode"));
        assert!(
            refused(&["the_arm"], &[], "elsewhere"),
            "another item's arm"
        );
    }

    #[test]
    fn a_module_with_no_owner_is_a_problem() {
        let found = census(&[lit("nobody_knows.rs", "f", "x")], &[], &[], &[]);
        assert!(
            found.iter().any(|f| f.contains("a module with no owner")),
            "{found:?}"
        );
    }

    #[test]
    fn a_hook_owed_in_another_spelling_is_owed_once() {
        assert!(one_hook("PostToolUseFailure", "post_tool_use_failure"));
        assert!(one_hook(
            "session.execution.failed",
            "SessionExecutionFailed"
        ));
        assert!(!one_hook("Stop", "StopFailure"));
    }

    #[test]
    fn the_scan_reads_each_place_a_decoder_names_a_string() {
        let file = syn::parse_file(
            r#"
        const KIND: &str = "kind_const";
        const ROLES: &[&str] = &[":planner"];
        const MARK: &str = ":sub:";
        const BOTH: &str = "both_ends";
        const ROW: SourceDescriptor = SourceDescriptor {
            name: "ours",
            kind: SourceKind::Agent { focus: "ours_too" },
        };
        const TOOLS: Tools = Tools { asking: &["asks"], dispatch: &["dispatches"], read: &["shown_only"] };
        fn decode(v: &Value, s: &str, field: impl Fn(&str) -> Option<&str>) {
            let _ = v["indexed"] == *"compared" || s == "rhs" || Some("some") == v.as_str();
            let _ = v.get("got").and_then(|x| x.pointer("/a/b"));
            let _ = field("helper") ;
            let _ = drift::missing_field("breadcrumb");
            let _ = s.strip_prefix("pre-");
            let _ = s.split_once(MARK);
            let _ = ROLES.iter().any(|r| s.ends_with(r));
            let _ = ["inline_a", "inline_b"].iter().find_map(|k| v.get(k));
            let _ = [":inline_tail"].iter().any(|r| s.ends_with(r));
            let _ = [TAIL].iter().any(|r| s.ends_with(r));
            let _ = ["after_bare"].iter().find_map(|k| v.get(k));
            let _ = s.starts_with(BOTH) || s.ends_with(BOTH);
            let _ = matches!(s, "m1" | "m2");
            let _ = vec![field("in_vec")];
            match s { "arm" => {}, _ => {} }
        }
        #[cfg(test)]
        fn skipped() { let _ = v["test_only"]; }
        #[cfg(all(test, unix))]
        mod also_skipped { fn f(v: &Value) { let _ = v["unix_test_only"]; } }
"#,
        )
        .expect("parses");
        let all = collect("x.rs", &file);
        assert!(
            all.iter()
                .any(|l| l.text == "inline_a" && l.item == "decode"),
            "an inline array's literal sits in its item: {all:?}"
        );
        let both: BTreeSet<Match> = all
            .iter()
            .filter(|l| l.text == "both_ends")
            .map(|l| l.how)
            .collect();
        assert_eq!(both, BTreeSet::from([Match::Prefix, Match::Suffix]));
        let got: BTreeMap<String, Match> = all.into_iter().map(|l| (l.text, l.how)).collect();
        for exact in [
            "kind_const",
            "asks",
            "dispatches",
            "indexed",
            "compared",
            "rhs",
            "some",
            "got",
            "a",
            "b",
            "helper",
            "in_vec",
            "m1",
            "m2",
            "arm",
            "inline_a",
            "inline_b",
            "after_bare",
        ] {
            assert_eq!(got.get(exact), Some(&Match::Exact), "{exact}: {got:?}");
        }
        assert_eq!(got.get("pre-"), Some(&Match::Prefix));
        assert_eq!(got.get(":sub:"), Some(&Match::Within));
        assert_eq!(got.get(":planner"), Some(&Match::Suffix));
        assert_eq!(got.get(":inline_tail"), Some(&Match::Suffix));
        for absent in [
            "shown_only",
            "breadcrumb",
            "test_only",
            "unix_test_only",
            "ours",
            "ours_too",
        ] {
            assert!(!got.contains_key(absent), "{absent}: {got:?}");
        }
    }

    #[test]
    fn the_scan_reads_a_required_keys_key_whatever_path_calls_it() {
        let file = syn::parse_file(
            r#"
        fn decode(obj: &Map) {
            let _ = crate::source::decoder::required(SOURCE_NAME, "pathed_event", "pathed", |k| obj.get(k));
            let _ = required(SOURCE_NAME, "bare_event", "bare", |k| obj.get(k));
            let _ = decoder::required_or_err(SOURCE_NAME, Some("erring_event"), "erring", |k| obj.get(k));
            let _ = required("namesake");
        }
"#,
        )
        .expect("parses");
        let got: BTreeSet<String> = collect("x.rs", &file).into_iter().map(|l| l.text).collect();
        assert_eq!(
            got,
            BTreeSet::from(["pathed", "bare", "erring", "namesake"].map(String::from))
        );
    }

    /// An export a plugin installer reads is exactly its decoder's dispatch
    /// arms, each a const, so the plugin forwards every event the decoder
    /// handles and nothing a bare literal could hide.
    #[test]
    fn every_exported_set_is_exactly_its_dispatch_arms() {
        for (module, dispatch, on, export) in [
            (
                "opencode.rs",
                "decode_oc_hook_payload",
                "event",
                "DECODED_EVENTS",
            ),
            ("dsh.rs", "decode_dsh_payload", "ty", "DECODED_EVENTS"),
            (
                "omp.rs",
                "decode_omp_hook_payload",
                "ty",
                "DECODED_HOOK_EVENTS",
            ),
            (
                "hermes.rs",
                "decode_hermes_hook_payload",
                "event",
                "DECODED_EVENTS",
            ),
        ] {
            let src = std::fs::read_to_string(source_root().join(module)).expect("readable");
            let file = syn::parse_file(&src).expect("parses");
            let (arms, bare) = dispatch_arms(&file, dispatch, on);
            assert!(
                bare.is_empty(),
                "{module}: an arm spells {bare:?}: name it as a const"
            );
            assert_eq!(arms, listed(&file, export), "{module}: arms vs {export}");
        }
    }
}
