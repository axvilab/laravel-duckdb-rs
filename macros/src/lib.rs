//! The macros of `laravel-duckdb`. Use them through that crate, which re-exports and documents
//! them: `laravel_duckdb::query!`, `laravel_duckdb::migrations!`, `#[derive(laravel_duckdb::FromRow)]`
//! and `#[derive(laravel_duckdb::IntoRow)]`.

mod fields;
mod from_row;
mod into_row;
mod migrations;
mod query;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Derives `laravel_duckdb::FromRow`. See that trait.
#[proc_macro_derive(FromRow, attributes(db))]
pub fn from_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    from_row::expand(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `laravel_duckdb::IntoRow`. See that trait.
#[proc_macro_derive(IntoRow, attributes(db))]
pub fn into_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    into_row::expand(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Builds a `laravel_duckdb::Query`. See `laravel_duckdb::query!`.
#[proc_macro]
pub fn query(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as query::Input);
    query::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Compiles a directory of DuckDB migrations into the binary. See `laravel_duckdb::migrations!`.
#[proc_macro]
pub fn migrations(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as migrations::Input);
    migrations::expand(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
