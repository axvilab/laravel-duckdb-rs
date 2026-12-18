//! What `FromRow` and `IntoRow` both read from a struct: its named fields, and each field's
//! column from `#[db(rename = "column")]` and `#[db(json)]`.

use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::token::Comma;
use syn::{Data, DataStruct, DeriveInput, Field, Fields, GenericArgument, LitStr, PathArguments, Type};

/// The named fields of the struct that `derive` is derived for.
pub fn named_fields(input: &DeriveInput, derive: &str) -> syn::Result<Punctuated<Field, Comma>> {
    if let Some(attr) = input.attrs.iter().find(|attr| attr.path().is_ident("db")) {
        return Err(syn::Error::new_spanned(
            attr,
            format!("`{derive}` doesn't support container `#[db]` attributes"),
        ));
    }
    let Data::Struct(DataStruct {
        fields: Fields::Named(fields),
        ..
    }) = &input.data
    else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            format!("`{derive}` requires a named-field struct"),
        ));
    };

    Ok(fields.named.clone())
}

/// A field's column.
pub struct Column {
    pub name: LitStr,
    pub json: bool,
}

impl Column {
    pub fn of(field: &Field, ident: &syn::Ident, derive: &str) -> syn::Result<Self> {
        let mut rename: Option<LitStr> = None;
        let mut json = false;
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("db")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    if rename.is_some() {
                        return Err(meta.error(format!("duplicate `{derive}` `rename`")));
                    }
                    rename = Some(meta.value()?.parse()?);
                } else if meta.path.is_ident("json") {
                    if json {
                        return Err(meta.error(format!("duplicate `{derive}` `json`")));
                    }
                    json = true;
                } else {
                    return Err(meta.error(format!(
                        "`{derive}` supports `#[db(rename = \"column\")]` and `#[db(json)]`"
                    )));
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
pub fn option_inner(ty: &Type) -> Option<&Type> {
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
