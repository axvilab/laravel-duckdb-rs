//! `migrations!`: a directory of DuckDB migrations compiled into the binary, in the shape of
//! Laravel Rust's `laravel::db::migrations!`.

use std::path::{Path, PathBuf};

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::{FnArg, Ident, Item, ItemFn, LitStr, Token, Type, Visibility};

/// `[vis] fn name = "directory"`.
pub struct Input {
    visibility: Visibility,
    name: Ident,
    directory: LitStr,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.peek(LitStr) {
            let literal: LitStr = input.parse()?;
            return Err(syn::Error::new(
                literal.span(),
                format!(
                    "declare migrations at module level, such as `laravel_duckdb::migrations!(fn duck_migrations = {:?})`",
                    literal.value()
                ),
            ));
        }

        let visibility = input.parse()?;
        input.parse::<Token![fn]>()?;
        let name = input.parse()?;
        input.parse::<Token![=]>()?;
        let directory = input.parse()?;

        Ok(Self {
            visibility,
            name,
            directory,
        })
    }
}

/// Includes each `.rs` file of the directory as a module, and defines a function that returns
/// their `Migrations`, each run in a transaction or not as its `migrate` parameter says.
pub fn expand(input: Input) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(input.directory.span(), message);
    let manifest = std::env::var("CARGO_MANIFEST_DIR").map_err(|_| error("`CARGO_MANIFEST_DIR` isn't set".into()))?;
    let directory = Path::new(&manifest).join(input.directory.value());
    let directory_path = directory
        .to_str()
        .ok_or_else(|| error(format!("`{}` isn't valid UTF-8", directory.display())))?
        .to_owned();
    let files = files(&directory).map_err(error)?;

    let mut modules = Vec::new();
    let mut wrappers = Vec::new();
    let mut migrations = Vec::new();
    let mut unparsed = false;
    for (index, file) in files.iter().enumerate() {
        let module = format_ident!("__{index}");
        let file_name = &file.file_name;
        modules.push(quote! {
            #[path = #file_name]
            mod #module;
        });

        // The compiler reports a file that doesn't parse at its own location once it's included.
        let text = std::fs::read_to_string(&file.path).ok();
        let Some(source) = text.as_deref().and_then(|text| syn::parse_file(text).ok()) else {
            unparsed = true;
            continue;
        };

        let function = migrate(&file.name, &source.items).map_err(error)?;
        let (step, wrapper) = step(&file.name, function, &module, index)?;
        let name = &file.name;
        wrappers.push(wrapper);
        migrations.push(quote! { ::laravel_duckdb::__Migration::__new(#name, #step) });
    }

    let body = if unparsed {
        quote! { ::laravel_duckdb::Migrations::default() }
    } else {
        quote! {
            #(#wrappers)*
            ::laravel_duckdb::Migrations::__new(::std::vec![#(#migrations),*])
        }
    };
    let container = format_ident!("__{}_duckdb_migrations", input.name.unraw());
    let Input { visibility, name, .. } = input;

    Ok(quote! {
        #[doc(hidden)]
        #[path = #directory_path]
        mod #container {
            #(#modules)*

            pub(super) fn load() -> ::laravel_duckdb::Migrations {
                #body
            }
        }

        #visibility fn #name() -> ::laravel_duckdb::Migrations {
            #container::load()
        }
    })
}

struct MigrationFile {
    name: String,
    file_name: String,
    path: PathBuf,
}

/// The directory's `.rs` files, in name order. Subdirectories and dotfiles are left out.
fn files(directory: &Path) -> Result<Vec<MigrationFile>, String> {
    let unreadable = |error: std::io::Error| format!("`{}` can't be read: {error}", directory.display());
    if !directory.is_dir() {
        return Err(format!("there's no migrations directory `{}`", directory.display()));
    }

    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        if !path.is_file() || path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let not_utf8 = || format!("migration `{}` isn't named in valid UTF-8", path.display());
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(not_utf8)?
            .to_owned();
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(not_utf8)?
            .to_owned();
        if name.starts_with('.') {
            continue;
        }
        files.push(MigrationFile { name, file_name, path });
    }
    files.sort_by(|left, right| left.name.cmp(&right.name));

    Ok(files)
}

/// The migration's `migrate` function. A file written with `up` and `down` gets the fix in its
/// error.
fn migrate<'a>(name: &str, items: &'a [Item]) -> Result<&'a ItemFn, String> {
    let fix = match (function(items, "up").is_some(), function(items, "down").is_some()) {
        (true, true) => Some("rename `up` to `migrate` and delete `down`"),
        (true, false) => Some("rename `up` to `migrate`"),
        (false, true) => Some("delete `down`"),
        (false, false) => None,
    };
    if let Some(fix) = fix {
        return Err(format!("migrations only run forward, so {fix} in migration `{name}`"));
    }

    function(items, "migrate").ok_or_else(|| format!("migration `{name}` has no top-level `pub async fn migrate`"))
}

fn function<'a>(items: &'a [Item], name: &str) -> Option<&'a ItemFn> {
    items.iter().find_map(|item| match item {
        Item::Fn(function) if function.sig.ident == name => Some(function),
        _ => None,
    })
}

/// The step for `migrate`, and the function that boxes its future. `&mut Transaction` runs it in
/// a transaction, and `&Connection` runs it without one.
fn step(name: &str, function: &ItemFn, module: &Ident, index: usize) -> syn::Result<(TokenStream, TokenStream)> {
    let ident = &function.sig.ident;
    let wrapper = format_ident!("__step_{index}");
    let parameter = match (function.sig.inputs.len(), function.sig.inputs.first()) {
        (1, Some(FnArg::Typed(parameter))) => Some(&*parameter.ty),
        _ => None,
    };

    match parameter {
        Some(ty) if is_reference_to(ty, "Transaction", true) => Ok((
            quote! { ::laravel_duckdb::__Step::Transaction(#wrapper) },
            quote! {
                fn #wrapper(tx: &mut ::laravel_duckdb::Transaction) -> ::laravel_duckdb::__StepFuture<'_> {
                    ::std::boxed::Box::pin(#module::#ident(tx))
                }
            },
        )),
        Some(ty) if is_reference_to(ty, "Connection", false) => Ok((
            quote! { ::laravel_duckdb::__Step::Connection(#wrapper) },
            quote! {
                fn #wrapper(db: &::laravel_duckdb::Connection) -> ::laravel_duckdb::__StepFuture<'_> {
                    ::std::boxed::Box::pin(#module::#ident(db))
                }
            },
        )),
        _ => Err(syn::Error::new(
            Span::call_site(),
            format!("`{ident}` in migration `{name}` must take `&mut duck::Transaction` or `&duck::Connection`"),
        )),
    }
}

/// Whether the type is a reference, mutable or not as `mutable` says, to a type whose path ends
/// in `name`, such as `&mut duck::Transaction` for `Transaction`.
fn is_reference_to(ty: &Type, name: &str, mutable: bool) -> bool {
    let Type::Reference(reference) = ty else {
        return false;
    };
    let Type::Path(path) = &*reference.elem else {
        return false;
    };

    reference.mutability.is_some() == mutable && path.path.segments.last().is_some_and(|segment| segment.ident == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_directory_gets_the_module_level_form_in_its_error() {
        let error = syn::parse_str::<Input>(r#""database/duckdb""#).err();

        assert_eq!(
            error.map(|error| error.to_string()).as_deref(),
            Some(
                r#"declare migrations at module level, such as `laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb")`"#
            )
        );
    }

    #[test]
    fn up_and_down_get_the_fix_in_their_error() {
        let file = syn::parse_file("pub async fn up() {} pub async fn down() {}").expect("the source parses");

        assert_eq!(
            migrate("2026_01_01_000000_create_events", &file.items).err().as_deref(),
            Some(
                "migrations only run forward, so rename `up` to `migrate` and delete `down` in migration \
                 `2026_01_01_000000_create_events`"
            )
        );
    }

    #[test]
    fn the_parameter_picks_a_transaction_or_a_connection() {
        let transaction: Type = syn::parse_str("&mut duck::Transaction").expect("the type parses");
        let connection: Type = syn::parse_str("&laravel_duckdb::Connection").expect("the type parses");

        assert!(is_reference_to(&transaction, "Transaction", true));
        assert!(!is_reference_to(&transaction, "Transaction", false));
        assert!(is_reference_to(&connection, "Connection", false));
        assert!(!is_reference_to(&connection, "Connection", true));
    }
}
