//! `#[derive(IntoRow)]`: each named field fills the column with the same name, with the
//! attributes of `FromRow`: `#[db(rename = "column")]` and `#[db(json)]`.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{DeriveInput, parse_quote_spanned};

use crate::fields::{Column, named_fields, option_inner};

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    let fields = named_fields(&input, "IntoRow")?;
    let name = input.ident;
    let mut generics = input.generics;
    let mut columns = Vec::new();
    let mut values = Vec::new();
    for field in fields {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        let Column { name: column, json } = Column::of(&field, ident, "IntoRow")?;
        let ty = &field.ty;
        let span = ty.span();
        // An `Option` field writes `None` as SQL NULL, not as JSON `null`.
        let value = match (json, option_inner(ty)) {
            (false, _) => quote_spanned!(span=> ::laravel_duckdb::Encode::encode(&self.#ident)),
            (true, Some(_)) => quote_spanned!(span=>
                ::laravel_duckdb::Encode::encode(&self.#ident.as_ref().map(::laravel_duckdb::Json))
            ),
            (true, None) => {
                quote_spanned!(span=> ::laravel_duckdb::Encode::encode(&::laravel_duckdb::Json(&self.#ident)))
            }
        };
        let bound = match (json, option_inner(ty)) {
            (false, _) => parse_quote_spanned!(span=> #ty: ::laravel_duckdb::Encode),
            (true, Some(inner)) => parse_quote_spanned!(span=>
                for<'__duckdb> ::core::option::Option<::laravel_duckdb::Json<&'__duckdb #inner>>: ::laravel_duckdb::Encode
            ),
            (true, None) => parse_quote_spanned!(span=>
                for<'__duckdb> ::laravel_duckdb::Json<&'__duckdb #ty>: ::laravel_duckdb::Encode
            ),
        };
        generics.make_where_clause().predicates.push(bound);
        columns.push(column);
        values.push(value);
    }
    let (implementation, types, constraints) = generics.split_for_impl();

    Ok(quote! {
        impl #implementation ::laravel_duckdb::IntoRow for #name #types #constraints {
            fn columns() -> ::core::option::Option<&'static [&'static str]> {
                ::core::option::Option::Some(&[#(#columns),*])
            }

            fn values(&self) -> ::std::vec::Vec<::laravel_duckdb::Param> {
                ::std::vec![#(#values),*]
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
            ("enum Record { One }", "`IntoRow` requires a named-field struct"),
            (
                "#[db(rename = \"records\")] struct Record { id: i64 }",
                "`IntoRow` doesn't support container",
            ),
            (
                "struct Record { #[db(default)] id: i64 }",
                "`IntoRow` supports `#[db(rename",
            ),
            (
                "struct Record { #[db(json, json)] value: String }",
                "duplicate `IntoRow` `json`",
            ),
        ] {
            let error = expand(syn::parse_str(input).expect("the input parses"))
                .expect_err("the input is invalid")
                .to_string();
            assert!(error.contains(message), "{input}: {error}");
        }
    }
}
