//! `#[derive(FromRow)]`: each named field reads the column with the same name. The attributes
//! match Laravel Rust's `db::FromRow`: `#[db(rename = "column")]` and `#[db(json)]`.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{
    Data, DataStruct, DeriveInput, Field, Fields, GenericArgument, LitStr, PathArguments, Type, parse_quote_spanned,
};

pub fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    if let Some(attr) = input.attrs.iter().find(|attr| attr.path().is_ident("db")) {
        return Err(syn::Error::new_spanned(
            attr,
            "`FromRow` doesn't support container `#[db]` attributes",
        ));
    }
    let Data::Struct(DataStruct {
        fields: Fields::Named(fields),
        ..
    }) = input.data
    else {
        return Err(syn::Error::new_spanned(
            input.ident,
            "`FromRow` requires a named-field struct",
        ));
    };
    let name = input.ident;
    let mut generics = input.generics;
    let mut assignments = Vec::new();
    for field in fields.named {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        let Column { name: column, json } = Column::of(&field, ident)?;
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

struct Column {
    name: LitStr,
    json: bool,
}

impl Column {
    fn of(field: &Field, ident: &syn::Ident) -> syn::Result<Self> {
        let mut rename: Option<LitStr> = None;
        let mut json = false;
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("db")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    if rename.is_some() {
                        return Err(meta.error("duplicate `FromRow` `rename`"));
                    }
                    rename = Some(meta.value()?.parse()?);
                } else if meta.path.is_ident("json") {
                    if json {
                        return Err(meta.error("duplicate `FromRow` `json`"));
                    }
                    json = true;
                } else {
                    return Err(meta.error("`FromRow` supports `#[db(rename = \"column\")]` and `#[db(json)]`"));
                }
                Ok(())
            })?;
        }

        Ok(Self {
            name: rename.unwrap_or_else(|| LitStr::new(&ident.unraw().to_string(), ident.span())),
            json,
        })
    }
}

/// `T` of a field written as `Option<T>`.
fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    match arguments.args.first()? {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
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
