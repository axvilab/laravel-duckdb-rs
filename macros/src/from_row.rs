//! `#[derive(FromRow)]`: each named field reads the column with the same name. The attributes
//! match Laravel Rust's `db::FromRow`: `#[db(rename = "column")]` and `#[db(json)]`.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{DeriveInput, parse_quote_spanned};

use crate::fields::{Column, named_fields, option_inner};

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    let fields = named_fields(&input, "FromRow")?;
    let name = input.ident;
    let mut generics = input.generics;
    let mut assignments = Vec::new();
    for field in fields {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        let Column { name: column, json } = Column::of(&field, ident, "FromRow")?;
        let ty = &field.ty;
        // An `Option` field reads SQL NULL and JSON null alike as `None`.
        let (decoded, unwrap) = match (json, option_inner(ty)) {
            (false, _) => (quote!(#ty), quote!()),
            (true, Some(inner)) => (
                quote!(::core::option::Option<::laravel_duckdb::Json<::core::option::Option<#inner>>>),
                quote!(.and_then(|__duckdb_value| __duckdb_value.0)),
            ),
            (true, None) => (quote!(::laravel_duckdb::Json<#ty>), quote!(.0)),
        };
        let span = ty.span();
        generics
            .make_where_clause()
            .predicates
            .push(parse_quote_spanned!(span=> #decoded: ::laravel_duckdb::Decode));
        assignments.push(quote_spanned!(span=> #ident: __duckdb_row.try_get::<#decoded>(#column)? #unwrap));
    }
    let (implementation, types, constraints) = generics.split_for_impl();

    Ok(quote! {
        impl #implementation ::laravel_duckdb::FromRow for #name #types #constraints {
            fn from_row(__duckdb_row: &::laravel_duckdb::Row) -> ::laravel_duckdb::Result<Self> {
                ::core::result::Result::Ok(Self { #(#assignments),* })
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_rows_have_actionable_errors() {
        for (input, message) in [
            ("enum Record { One }", "requires a named-field struct"),
            ("struct Record(i64);", "requires a named-field struct"),
            (
                "#[db(rename = \"records\")] struct Record { id: i64 }",
                "doesn't support container `#[db]` attributes",
            ),
            ("struct Record { #[db(default)] id: i64 }", "supports `#[db(rename"),
            (
                "struct Record { #[db(rename = \"a\", rename = \"b\")] id: i64 }",
                "duplicate `FromRow` `rename`",
            ),
            (
                "struct Record { #[db(json, json)] value: String }",
                "duplicate `FromRow` `json`",
            ),
        ] {
            let error = expand(syn::parse_str(input).expect("the input parses"))
                .expect_err("the input is invalid")
                .to_string();
            assert!(error.contains(message), "{input}: {error}");
        }
    }
}
