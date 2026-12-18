//! Substrate/Anchor CCIM Harvester — parses Substrate pallet source AND
//! Solana Anchor programs via `syn`, emitting a CCIM-compatible JSON
//! structure on stdout.
//!
//! Usage: harvester <path-to-pallet-src>
//!        harvester <path-to-runtime-dir> (recursively walks .rs files)
//!
//! Output consumed by playground/substrate/builder.py (RustCCIMBuilder).
//! Anchor programs appear in the same `pallets` map (one entry per
//! #[program] module): dispatchables = instruction handlers, storage_items
//! = #[derive(Accounts)] account structs.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process;

use anyhow::Result;
use quote::ToTokens;
use serde::Serialize;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, File, GenericArgument, Item, Meta,
    PathArguments, Type,
};
use walkdir::WalkDir;

// ---- CCIM-compatible data model (maps to playground/substrate/ccim.py) ----

#[derive(Debug, Serialize, Default)]
struct StorageItem {
    name: String,
    ty: String,           // StorageValue | StorageMap | StorageDoubleMap | Accounts struct
    key_type: String,
    value_type: String,
    query_fn: String,
    storage_type: String, // ValueQuery | OptionQuery | ...
}

#[derive(Debug, Serialize, Default)]
struct Dispatchable {
    name: String,
    weight: String,
    origin: String,
    parameters: Vec<String>,
    reads: Vec<String>,
    writes: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
struct CrossCall {
    callee_pallet: String,
    callee_fn: String,
}

#[derive(Debug, Serialize, Default)]
struct PalletInfo {
    name: String,
    storage_items: Vec<StorageItem>,
    dispatchables: Vec<Dispatchable>,
    events: Vec<String>,
    errors: Vec<String>,
    cross_calls: Vec<CrossCall>,
}

#[derive(Debug, Serialize, Default)]
struct HarvestOutput {
    pallets: BTreeMap<String, PalletInfo>,
    metadata_version: String,
}

// ---- attribute helpers -----------------------------------------------------

fn attr_parts(attr: &Attribute) -> Vec<String> {
    attr.path()
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect()
}

fn has_attr(items: &[Attribute], names: &[&str]) -> bool {
    items.iter().any(|a| {
        let p = attr_parts(a);
        p.len() == names.len() && names.iter().zip(&p).all(|(n, q)| *n == q)
    })
}

fn attr_path_string(attr: &Attribute) -> Option<String> {
    if let Meta::List(ml) = &attr.meta {
        let s = ml.tokens.to_string();
        return (!s.is_empty()).then(|| s);
    }
    None
}

fn extract_getter_fn(attrs: &[Attribute]) -> String {
    for a in attrs {
        let p = attr_parts(a);
        if p.len() >= 2 && p[0] == "pallet" && p[1] == "getter" {
            if let Some(t) = attr_path_string(a) {
                if let Some(fn_name) = t.split_whitespace().nth(1) {
                    return fn_name.trim_matches(';').trim().to_string();
                }
            }
        }
    }
    String::new()
}

// ---- type helpers ----------------------------------------------------------

fn type_path_name(ty: &Type) -> String {
    if let Type::Path(tp) = ty {
        if let Some(last) = tp.path.segments.last() {
            return last.ident.to_string();
        }
    }
    if let Type::Reference(r) = ty {
        return type_path_name(&r.elem);
    }
    String::new()
}

fn storage_details(ty: &Type, out: &mut StorageItem) {
    if let Type::Path(tp) = ty {
        if let Some(seg) = tp.path.segments.last() {
            out.ty = seg.ident.to_string();
            if let PathArguments::AngleBracketed(args) = &seg.arguments {
                let mut types: Vec<String> = vec![];
                for a in &args.args {
                    if let GenericArgument::Type(t) = a {
                        types.push(type_path_name(t));
                    }
                }
                // For Storage{Value,Map,DoubleMap}: skip first T param.
                //   StorageValue<_, V, Q>              -> [0]=T [1]=V [2]=Q
                //   StorageMap<_, H, K, V, Q>          -> [0]=T [1]=H [2]=K [3]=V [4]=Q
                //   StorageDoubleMap<_, H1,H2,K1,K2,V,Q> -> [0]=T [1,2]=H [...] [3]=K1 [4]=K2 [5]=V [6]=Q
                match out.ty.as_str() {
                    "StorageValue" => {
                        if types.len() >= 3 {
                            out.value_type = types[1].clone();
                            out.storage_type = types[2].clone();
                        }
                    }
                    "StorageMap" => {
                        if types.len() >= 5 {
                            out.key_type = types[2].clone();
                            out.value_type = types[3].clone();
                            out.storage_type = types[4].clone();
                        }
                    }
                    "StorageDoubleMap" => {
                        if types.len() >= 7 {
                            out.key_type = format!("{},{}", types[3], types[4]);
                            out.value_type = types[5].clone();
                            out.storage_type = types[6].clone();
                        }
                    }
                    _ => {
                        if types.len() >= 3 {
                            out.value_type = types[1].clone();
                        }
                    }
                }
            }
        }
    }
}

// ---- body walker (reads / writes / cross-pallet calls) ---------------------

#[derive(Default)]
struct BodyWalker {
    reads: HashSet<String>,
    writes: HashSet<String>,
    cross_calls: Vec<CrossCall>,
}

impl BodyWalker {
    fn record_read(&mut self, base: &str) {
        if !base.is_empty() {
            self.reads.insert(base.to_string());
        }
    }
    fn record_write(&mut self, base: &str, method: &str) {
        if !base.is_empty() {
            self.writes.insert(format!("{}::{}", base, method));
        }
    }
    fn record_cross(&mut self, segs: &[String]) {
        // T::OtherPallet::method  /  <T as Config>::OtherPallet::method
        if segs.len() < 3 {
            return;
        }
        let (callee, fname) = (segs[segs.len() - 2].clone(), segs[segs.len() - 1].clone());
        self.cross_calls.push(CrossCall {
            callee_pallet: callee,
            callee_fn: fname,
        });
    }
    /// record an account-field WRITE for Anchor/Solana:
    /// ctx.accounts.<acct>.<field> = ...  (direct state mutation) and
    /// &mut ctx.accounts.<acct> ... (borrow). Records "<acct> field" so the
    /// coverage gate sees the handler as state-modifying.
    fn record_account_write(&mut self, path_segs: &[String]) {
        // find the account name: look for the segment after "accounts"
        // (ctx.accounts.<ACCT>.<field>), else the last path segment before
        // the final field.
        if let Some(pos) = path_segs.iter().position(|s| s == "accounts") {
            if pos + 1 < path_segs.len() {
                let acct = &path_segs[pos + 1];
                if !acct.is_empty() && acct.as_str() != "ctx" {
                    let field = path_segs.last().cloned().unwrap_or_default();
                    let label = if field.is_empty() || field.as_str() == acct.as_str() {
                        acct.clone()
                    } else {
                        format!("{}::{}", acct, field)
                    };
                    self.writes.insert(label);
                    return;
                }
            }
        }
        if path_segs.len() >= 2 {
            // fallback: last two segments (e.g. order.<field>)
            let n = path_segs.len();
            self.writes.insert(format!("{}::{}", path_segs[n - 2], path_segs[n - 1]));
        }
    }
}

impl<'ast> Visit<'ast> for BodyWalker {
    fn visit_expr(&mut self, node: &'ast Expr) {
        match node {
            Expr::Assign(assign) => {
                // Anchor/Solana state mutation: ctx.accounts.x.field = ...
                if let Expr::Field(fe) = assign.left.as_ref() {
                    let mut segs: Vec<String> = vec![];
                    let mut cur: &Expr = &fe.base;
                    let mut parts = vec![fe.member.to_token_stream().to_string()];
                    loop {
                        match cur {
                            Expr::Field(f2) => {
                                parts.push(f2.member.to_token_stream().to_string());
                                cur = &f2.base;
                            }
                            Expr::Path(p) => {
                                for s in p.path.segments.iter().rev() {
                                    parts.push(s.ident.to_string());
                                }
                                break;
                            }
                            _ => break,
                        }
                    }
                    parts.reverse();
                    segs = parts;
                    // strip &mut / references
                    let segs: Vec<String> = segs
                        .iter()
                        .map(|s| s.trim_matches('&').trim().to_string())
                        .filter(|s| !s.is_empty() && s != "mut")
                        .collect();
                    self.record_account_write(&segs);
                } else if let Expr::Path(lp) = assign.left.as_ref() {
                    let segs: Vec<String> = lp
                        .path
                        .segments
                        .iter()
                        .map(|s| s.ident.to_string())
                        .collect();
                    self.record_account_write(&segs);
                }
                visit::visit_expr(self, node);
            }
            Expr::MethodCall(mc) => {
                let m = mc.method.to_string();
                // Anchor CPI / SPL token writes + Solana Program method calls
                if matches!(m.as_str(),
                            "transfer" | "transfer_checked" | "close" | "close_account"
                            | "mint_to" | "burn" | "burn_from" | "freeze_account"
                            | "thaw_account" | "approve" | "revoke" | "settle_funds"
                            | "invoke" | "invoke_signed" | "sign" | "realloc"
                            | "add_lamports" | "sub_lamports" | "assign"
                            | "set_authority" | "withdraw" | "deposit") {
                    let base = match mc.receiver.as_ref() {
                        Expr::Path(p) => p
                            .path
                            .segments
                            .iter()
                            .map(|s| s.ident.to_string())
                            .collect::<Vec<_>>()
                            .join("::"),
                        Expr::Field(fe) => {
                            // ctx.accounts.<acct>.method(...) — treat as a write to <acct>
                            let mut parts = vec![fe.member.to_token_stream().to_string()];
                            let mut cur: &Expr = &fe.base;
                            loop {
                                match cur {
                                    Expr::Field(f2) => { parts.push(f2.member.to_token_stream().to_string()); cur = &f2.base; }
                                    Expr::Path(p) => {
                                        for s in p.path.segments.iter().rev() {
                                            parts.push(s.ident.to_string());
                                        }
                                        break;
                                    }
                                    _ => break,
                                }
                            }
                            parts.reverse();
                            let segs: Vec<String> = parts
                                .iter()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty() && s != "ctx")
                                .collect();
                            if let Some(pos) = segs.iter().position(|s| s == "accounts") {
                                if pos + 1 < segs.len() {
                                    return self.record_write(&segs[pos + 1], &m);
                                }
                            }
                            segs.join("::")
                        }
                        _ => String::new(),
                    };
                    if !base.is_empty() {
                        self.record_write(&base, &m);
                    }
                } else {
                    let base = match mc.receiver.as_ref() {
                        Expr::Path(p) => p
                            .path
                            .segments
                            .last()
                            .map(|s| s.ident.to_string())
                            .unwrap_or_default(),
                        Expr::Paren(pr) => match pr.expr.as_ref() {
                            Expr::Path(p) => p
                                .path
                                .segments
                                .last()
                                .map(|s| s.ident.to_string())
                                .unwrap_or_default(),
                            _ => String::new(),
                        },
                        _ => String::new(),
                    };
                    if matches!(m.as_str(), "put" | "insert" | "take" | "mutate" | "delete" | "kill" | "set") {
                        self.record_write(&base, &m);
                    } else if m == "get" {
                        self.record_read(&base);
                    }
                }
            }
            Expr::Path(p) => {
                let segs: Vec<String> = p.path.segments.iter().map(|s| s.ident.to_string()).collect();
                if segs.len() < 2 {
                    // fall through to descendants
                } else {
                    let last = segs.last().unwrap().clone();
                    if last == "get" {
                        self.record_read(&segs[..segs.len() - 1].join("::"));
                    } else if matches!(last.as_str(), "put" | "insert" | "take" | "mutate" | "delete" | "kill") {
                        let base = segs[..segs.len() - 1].join("::");
                        self.record_write(&base, &last);
                    } else {
                        self.record_cross(&segs);
                    }
                }
            }
            _ => {}
        }
        visit::visit_expr(self, node);
    }
}

// ---- harvesting (Substrate pallets) ----------------------------------------

fn harvest_dispatchable(f: &syn::ImplItemFn) -> Option<Dispatchable> {
    let name = f.sig.ident.to_string();
    if name.starts_with('_') || name == "new" {
        return None;
    }
    let mut origin = String::from("SignedCaller");
    let mut params: Vec<String> = vec![];
    for input in &f.sig.inputs {
        if let syn::FnArg::Typed(pat) = input {
            let param_name = match pat.pat.as_ref() {
                syn::Pat::Ident(id) => id.ident.to_string(),
                _ => "_".to_string(),
            };
            let ty = type_path_name(&pat.ty);
            if param_name == "origin" {
                origin = "Root/Signed/Nothing".to_string();
            } else {
                params.push(format!("{}: {}", param_name, ty));
            }
        }
    }
    let mut weight = String::new();
    for a in &f.attrs {
        let p = attr_parts(a);
        if p.len() >= 2 && p[0] == "pallet" && p[1] == "weight" {
            if let Some(t) = attr_path_string(a) {
                weight = t.trim_matches(';').to_string();
            }
        }
    }
    let mut walker = BodyWalker::default();
    visit::visit_block(&mut walker, &f.block);
    Some(Dispatchable {
        name,
        weight,
        origin,
        parameters: params,
        reads: walker.reads.into_iter().collect(),
        writes: walker.writes.into_iter().collect(),
    })
}

fn harvest_module(mod_name: &str, items: &[Item], out: &mut BTreeMap<String, PalletInfo>) {
    let mut info = PalletInfo {
        name: mod_name.to_string(),
        ..Default::default()
    };
    for item in items {
        match item {
            Item::Type(t) if has_attr(&t.attrs, &["pallet", "storage"]) => {
                let mut si = StorageItem {
                    name: t.ident.to_string(),
                    ..Default::default()
                };
                si.query_fn = extract_getter_fn(&t.attrs);
                storage_details(&t.ty, &mut si);
                if !info.storage_items.iter().any(|x| x.name == si.name) {
                    info.storage_items.push(si);
                }
            }
            Item::Enum(e) if has_attr(&e.attrs, &["pallet", "event"]) => {
                for v in &e.variants {
                    info.events.push(v.ident.to_string());
                }
            }
            Item::Enum(e) if has_attr(&e.attrs, &["pallet", "error"]) => {
                for v in &e.variants {
                    info.errors.push(v.ident.to_string());
                }
            }
            Item::Impl(im) if has_attr(&im.attrs, &["pallet", "call"]) => {
                for it in &im.items {
                    if let syn::ImplItem::Fn(f) = it {
                        if let Some(d) = harvest_dispatchable(f) {
                            info.dispatchables.push(d);
                        }
                    }
                }
            }
            Item::Mod(m) => {
                if let Some((_, inner)) = &m.content {
                    harvest_module(&m.ident.to_string(), inner, out);
                }
            }
            _ => {}
        }
    }
    let has_content = !info.storage_items.is_empty() || !info.dispatchables.is_empty()
        || !info.events.is_empty() || !info.errors.is_empty();
    if has_content {
        let entry = out.entry(mod_name.to_string()).or_default();
        entry.name = mod_name.to_string();
        entry.storage_items.extend(info.storage_items);
        entry.dispatchables.extend(info.dispatchables);
        entry.events.extend(info.events);
        entry.errors.extend(info.errors);
    }
}

// ---- harvesting (Solana Anchor programs) -----------------------------------


/// `Context<Borrow>` / `Context<'_, '_, '_, '_, Borrow>` -> "Borrow".
/// (Types live in the segment's ANGLE-BRACKETED arguments, not in the path
/// segments — the previous extraction returned the literal "Context", so no
/// instruction was ever linked to its accounts struct.)
fn context_struct_name(ty: &Type) -> Option<String> {
    let tp = match ty {
        Type::Path(tp) => tp,
        _ => return None,
    };
    let seg = tp.path.segments.last()?;
    if let syn::PathArguments::AngleBracketed(ab) = &seg.arguments {
        for arg in &ab.args {
            if let syn::GenericArgument::Type(Type::Path(tp2)) = arg {
                if let Some(s2) = tp2.path.segments.last() {
                    return Some(s2.ident.to_string());
                }
            }
        }
    }
    None
}

/// Harvest an Anchor instruction handler fn: `pub fn create(ctx: Context<Create>, order: OrderConfig) -> Result<()>`.
/// origin: "Program"; parameters include the Context<T> accounts struct ref + typed order args.
///
/// `accts` maps every #[derive(Accounts)] struct name to its (mutable, read-only)
/// field names. Anchor instructions usually delegate to `instructions::<name>
/// ::handler(ctx, ..)`, so the BODY walker sees no writes at all (Zynk: all 38
/// instructions had empty reads/writes and the coverage checklist then listed
/// "0 state-modifying entry points"). The accounts struct IS the state surface:
/// fields carrying `#[account(mut)]` are written by the instruction, the rest
/// are read.
fn harvest_anchor_fn(
    f: &syn::ItemFn,
    accts: &BTreeMap<String, (Vec<String>, Vec<String>)>,
) -> Option<Dispatchable> {
    let name = f.sig.ident.to_string();
    if name.starts_with('_') {
        return None;
    }
    let mut params: Vec<String> = vec![];
    let mut context_name = String::from("");
    for input in &f.sig.inputs {
        if let syn::FnArg::Typed(pat) = input {
            let param_name = match pat.pat.as_ref() {
                syn::Pat::Ident(id) => id.ident.to_string(),
                _ => "_".to_string(),
            };
            // ctx: Context<Create> / ctx: Context<'_, '_, '_, '_, Create>
            let ty_str = match pat.ty.as_ref() {
                Type::Path(tp) => {
                    let segs: Vec<String> = tp.path.segments.iter().map(|s| s.ident.to_string()).collect();
                    segs.join("::")
                }
                Type::Reference(r) => type_path_name(&r.elem),
                _ => String::new(),
            };
            if ty_str.contains("Context") || param_name == "ctx" {
                context_name = context_struct_name(pat.ty.as_ref())
                    .unwrap_or_else(|| "Context".to_string());
                params.push(format!("ctx: Context<{}>", context_name));
            } else {
                params.push(format!("{}: {}", param_name, ty_str));
            }
        }
    }
    let mut walker = BodyWalker::default();
    visit::visit_block(&mut walker, &f.block);
    let mut reads = walker.reads;
    let mut writes = walker.writes;
    // accounts-driven state surface (see the doc comment): mut fields are
    // writes, the rest are reads. This is what makes the coverage checklist
    // non-empty for Anchor programs that delegate their bodies.
    if !context_name.is_empty() {
        if let Some((muts, plain)) = accts.get(&context_name) {
            for m in muts {
                writes.insert(format!("ctx.accounts.{}", m));
            }
            for r in plain {
                reads.insert(format!("ctx.accounts.{}", r));
            }
        }
    }
    Some(Dispatchable {
        name,
        weight: String::from("anchor"),
        origin: String::from("Program"),
        parameters: params,
        reads: reads.into_iter().collect(),
        writes: writes.into_iter().collect(),
    })
}

/// Harvest a #[derive(Accounts)] struct as a StorageItem (its fields = the
/// accounts the instruction touches). Fields carrying mut = writable.
fn accounts_struct_surface(s: &syn::ItemStruct) -> StorageItem {
    let mut accounts: Vec<String> = vec![];
    let mut mutable: Vec<String> = vec![];
    for field in &s.fields {
        let fname = match &field.ident {
            Some(id) => id.to_string(),
            None => String::new(),
        };
        let ty = type_path_name(&field.ty);
        let is_mut = field.attrs.iter().any(|a| {
            // ONLY an explicit `mut` inside #[account(...)] marks a field
            // writable. The previous test matched ANY #[account(...)]
            // constraint (has_one/seeds/constraint/...) as well as a bare
            // #[mut], so nearly every field looked mutable and the signal was
            // useless for the coverage checklist.
            a.path().is_ident("account")
                && a.meta.to_token_stream().to_string().contains("mut")
        });
        accounts.push(format!("{}: {}", fname, ty));
        if is_mut {
            mutable.push(fname);
        }
    }
    StorageItem {
        name: s.ident.to_string(),
        ty: "Accounts".to_string(),
        key_type: mutable.join(","),
        value_type: accounts.join("; "),
        query_fn: String::new(),
        storage_type: "anchor_accounts".to_string(),
    }
}


/// True when a struct derives Anchor's `Accounts`.
fn is_accounts_struct(s: &syn::ItemStruct) -> bool {
    s.attrs.iter().any(|a| {
        let p = attr_parts(a);
        p == ["derive"] && attr_path_string(a).map_or(false, |t| t.contains("Accounts"))
    })
}

/// (mutable, read-only) field names of a `#[derive(Accounts)]` struct —
/// `mut` inside `#[account(...)]` is the writable signal.
fn accounts_mut_fields(s: &syn::ItemStruct) -> (Vec<String>, Vec<String>) {
    let mut muts: Vec<String> = vec![];
    let mut plain: Vec<String> = vec![];
    for field in &s.fields {
        let fname = match &field.ident {
            Some(id) => id.to_string(),
            None => continue,
        };
        let is_mut = field.attrs.iter().any(|a| {
            a.path().is_ident("account")
                && a.meta.to_token_stream().to_string().contains("mut")
        });
        if is_mut {
            muts.push(fname);
        } else {
            plain.push(fname);
        }
    }
    (muts, plain)
}

/// Collect every #[derive(Accounts)] struct in `items` (recursing into mods)
/// into name -> (mut fields, plain fields). Run BEFORE harvesting the
/// #[program] module so instruction handlers can be linked to their accounts.
fn collect_accounts_map(
    items: &[Item],
    out: &mut BTreeMap<String, (Vec<String>, Vec<String>)>,
) {
    for item in items {
        match item {
            Item::Struct(s) if is_accounts_struct(s) => {
                out.insert(s.ident.to_string(), accounts_mut_fields(s));
            }
            Item::Mod(m) => {
                if let Some((_, inner)) = &m.content {
                    collect_accounts_map(inner, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_anchor_program_file(
    file: &File,
    programs: &mut BTreeMap<String, PalletInfo>,
    accts: &BTreeMap<String, (Vec<String>, Vec<String>)>,
) {
    // `accts` is built GLOBALLY by main() across every .rs file: the #[program]
    // module lives in lib.rs while the #[derive(Accounts)] structs are
    // normally declared next to each instruction in instructions/*.rs, so a
    // per-file map would never contain the struct an instruction references.
    // Walk the whole file: #[program] mod blocks = instruction handlers;
    // #[derive(Accounts)] structs anywhere in scope = the account surface
    // (they may be declared in sibling modules like auction.rs, so each
    // harvest_file call only sees its own file — acceptable: the program
    // module and its accounts struct usually share lib.rs or are imported;
    // the builder walks every .rs so the structs are found where declared).
    for item in &file.items {
        // #[derive(Accounts)] struct (top level or nested mod)
        collect_accounts_struct(item, programs);
        if let Item::Mod(m) = item {
            if has_attr(&m.attrs, &["program"]) {
                let name = m.ident.to_string();
                let mut info = PalletInfo {
                    name: name.clone(),
                    ..Default::default()
                };
                if let Some((_, inner)) = &m.content {
                    for it in inner {
                        if let syn::Item::Fn(f) = it {
                            if let Some(d) = harvest_anchor_fn(f, accts) {
                                info.dispatchables.push(d);
                            }
                        }
                    }
                }
                let entry = programs.entry(name.clone()).or_default();
                entry.name = name;
                entry.dispatchables.extend(info.dispatchables);
            }
        }
        if let Item::Fn(f) = item {
            // some Anchor programs put handlers at top level with #[program]
            if has_attr(&f.attrs, &["program"]) {
                if let Some(d) = harvest_anchor_fn(f, accts) {
                    let entry = programs.entry("program".to_string()).or_default();
                    if entry.name.is_empty() { entry.name = "program".to_string(); }
                    entry.dispatchables.push(d);
                }
            }
        }
    }
}

fn collect_accounts_struct(item: &Item, programs: &mut BTreeMap<String, PalletInfo>) {
    match item {
        Item::Struct(s) if s.attrs.iter().any(|a| {
            let p = attr_parts(a);
            p == ["derive"] && attr_path_string(a).map_or(false, |t| t.contains("Accounts"))
        }) => {
            let si = accounts_struct_surface(s);
            let entry = programs.entry("__accounts__".to_string()).or_default();
            if !entry.storage_items.iter().any(|x| x.name == si.name) {
                entry.storage_items.push(si);
            }
        }
        Item::Mod(m) => {
            if let Some((_, inner)) = &m.content {
                for it in inner {
                    collect_accounts_struct(it, programs);
                }
            }
        }
        _ => {}
    }
}

// ---- entry ----------------------------------------------------------------

fn harvest_file(path: &Path) -> Result<File> {
    let src = std::fs::read_to_string(path)?;
    Ok(syn::parse_file(&src)?)
}

/// A Substrate pallet lives in `mod pallet`, so every pallet would key as
/// "pallet" and collapse into one map entry. Use the crate name instead.
fn crate_name_for(file: &Path) -> String {
    let mut dir = file.parent();
    let mut hops = 0;
    while let Some(d) = dir {
        let c = d.join("Cargo.toml");
        if c.is_file() {
            if let Ok(txt) = std::fs::read_to_string(&c) {
                let mut in_pkg = false;
                for line in txt.lines() {
                    let l = line.trim();
                    if l.starts_with('[') {
                        in_pkg = l.starts_with("[package]");
                        continue;
                    }
                    if in_pkg && l.starts_with("name") {
                        if let Some(v) = l.splitn(2, '=').nth(1) {
                            let n = v.trim().trim_matches('"').trim().to_string();
                            if !n.is_empty() {
                                return n;
                            }
                        }
                    }
                }
            }
        }
        hops += 1;
        if hops > 6 {
            break;
        }
        dir = d.parent();
    }
    file.parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("Usage: harvester <path-to-rust-source-or-dir>");
        process::exit(1);
    }
    let target = PathBuf::from(&args[1]);
    let mut all: BTreeMap<String, PalletInfo> = BTreeMap::new();

    let collect = |items: Vec<Item>, _out: &mut BTreeMap<String, PalletInfo>,
                   crate_name: &str| {
        for item in items {
            if let Item::Mod(m) = item {
                let mut name = m.ident.to_string();
                if name == "pallet" && !crate_name.is_empty() {
                    name = crate_name.to_string();
                }
                if let Some((_, inner)) = &m.content {
                    harvest_module(&name, inner, _out);
                }
            }
        }
    };

    if target.is_dir() {
        let mut files: Vec<(PathBuf, File)> = Vec::new();
        for entry in WalkDir::new(&target)
            .into_iter()
            // Skip dependency/build dirs: the cargo registry in the workspace
            // holds tens of thousands of .rs files (Hyperbridge: 42k of 42.6k)
            // and made the walk blow the 180s probe timeout -> empty CCIM.
            .filter_entry(|e| {
                e.depth() == 0
                    || !matches!(
                        e.file_name().to_string_lossy().as_ref(),
                        ".cargo" | "target" | "node_modules" | ".git"
                    )
            })
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().map_or(false, |x| x == "rs"))
        {
            if let Ok(file) = harvest_file(entry.path()) {
                files.push((entry.path().to_path_buf(), file));
            }
        }
        // PASS A (global): every #[derive(Accounts)] struct, wherever it lives.
        let mut accts: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
        for (_, f) in &files {
            collect_accounts_map(&f.items, &mut accts);
        }
        // PASS B: harvest the #[program] modules with that map.
        for (path, file) in files {
            collect_anchor_program_file(&file, &mut all, &accts);
            collect(file.items, &mut all, &crate_name_for(&path));
        }
    } else if let Ok(file) = harvest_file(&target) {
        let mut accts: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
        collect_accounts_map(&file.items, &mut accts);
        collect_anchor_program_file(&file, &mut all, &accts);
        collect(file.items, &mut all, &crate_name_for(&target));
    }

    // prune: drop the accounts-only pseudo-pallet if no program handlers were
    // found anywhere (a pure Substrate repo shouldn't carry __accounts__)
    if !all.values().any(|p| !p.dispatchables.is_empty()) {
        all.remove("__accounts__");
    }

    let output = HarvestOutput {
        pallets: all,
        metadata_version: "1.0".to_string(),
    };
    println!("{}", serde_json::to_string_pretty(&output).unwrap());
}
