//! `query!`: SQL with `{value}` and `{...values}` bindings captured from the surrounding scope.
//! The rules follow Laravel Rust's `db::query!`, with DuckDB's quoting.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Expr, Ident, LitStr, Token};

pub struct Input {
    connection: Option<Expr>,
    sql: LitStr,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let connection = if input.peek(LitStr) {
            None
        } else {
            let connection = input.parse()?;
            input.parse::<Token![,]>()?;
            Some(connection)
        };
        let sql = input.parse()?;
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
        if !input.is_empty() {
            return Err(input.error("expected a SQL literal, optionally preceded by a connection"));
        }

        Ok(Self { connection, sql })
    }
}

enum Part {
    Sql(String),
    Value(Expr),
    /// Each item of a collection, separated by commas.
    Spread(Expr),
}

enum State {
    Sql,
    Quote(char),
    LineComment,
    BlockComment(usize),
    DollarQuote(String),
}

pub fn expand(input: &Input) -> syn::Result<TokenStream> {
    let parts = parse_template(&input.sql)?;
    let start = input.connection.as_ref().map_or_else(
        || quote! { ::laravel_duckdb::Query::__template() },
        |connection| quote! { (#connection).__template() },
    );
    let query = Ident::new("__duckdb_query", Span::mixed_site());
    let sql = Ident::new("__duckdb_sql", Span::mixed_site());
    let empty = Ident::new("__duckdb_empty_list", Span::mixed_site());
    let value = Ident::new("__duckdb_value", Span::mixed_site());
    let first = Ident::new("__duckdb_first", Span::mixed_site());
    let steps = parts.into_iter().map(|part| match part {
        Part::Sql(text) => quote! { #sql.push_str(#text); },
        Part::Value(name) => quote! { #query = #query.__bind(&mut #sql, &#name); },
        Part::Spread(name) => quote! {
            let mut #first = true;
            for #value in (#name).iter() {
                if !#first {
                    #sql.push_str(", ");
                }
                #first = false;
                #query = #query.__bind(&mut #sql, #value);
            }
            #empty |= #first;
        },
    });

    Ok(quote! {{
        let mut #query = #start;
        let mut #sql = ::std::string::String::new();
        let mut #empty = false;
        #(#steps)*
        #query.__finish(#sql, #empty)
    }})
}

fn parse_template(literal: &LitStr) -> syn::Result<Vec<Part>> {
    let text = literal.value();
    let mut parts = Vec::new();
    let mut chunk = String::new();
    let mut state = State::Sql;
    let mut offset = 0;
    while offset < text.len() {
        let remaining = &text[offset..];
        let Some(ch) = remaining.chars().next() else {
            break;
        };
        if remaining.starts_with("{{") || remaining.starts_with("}}") {
            chunk.push(ch);
            offset += 2;
            continue;
        }
        if ch == '{' {
            if !matches!(state, State::Sql) {
                return Err(error(
                    literal,
                    "bindings can't appear inside SQL quotes or comments; use doubled braces for literal braces",
                ));
            }
            let end = remaining
                .find('}')
                .ok_or_else(|| error(literal, "unclosed SQL binding"))?;
            let binding = parse_binding(remaining[1..end].trim(), literal)?;
            parts.push(Part::Sql(std::mem::take(&mut chunk)));
            parts.push(binding);
            offset += end + 1;
            continue;
        }
        if ch == '}' {
            return Err(error(literal, "unmatched closing brace; use `}}` for a literal brace"));
        }

        let consumed = step(&mut state, remaining, ch, literal)?;
        chunk.push_str(&remaining[..consumed]);
        offset += consumed;
    }
    if !matches!(state, State::Sql | State::LineComment) {
        return Err(error(literal, "unclosed SQL quote or comment"));
    }
    parts.push(Part::Sql(chunk));

    Ok(parts)
}

/// Advance the scanner past `ch`, the first character of `remaining`, and return how many bytes
/// it consumed.
fn step(state: &mut State, remaining: &str, ch: char, literal: &LitStr) -> syn::Result<usize> {
    let mut consumed = ch.len_utf8();
    match state {
        State::Sql => {
            if remaining.starts_with("--") {
                *state = State::LineComment;
            } else if remaining.starts_with("/*") {
                *state = State::BlockComment(1);
                consumed = 2;
            } else if matches!(ch, '\'' | '"') {
                *state = State::Quote(ch);
            } else if ch == '$' {
                if let Some(tag) = dollar_quote(remaining) {
                    consumed = tag.len();
                    *state = State::DollarQuote(tag.to_owned());
                } else if remaining[1..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(error(literal, "use captured bindings instead of `$` SQL parameters"));
                }
            } else if ch == '?' {
                return Err(error(literal, "use captured bindings instead of `?` SQL parameters"));
            }
        }
        State::Quote(quote) => {
            if ch == *quote {
                if remaining[1..].starts_with(*quote) {
                    consumed = 2;
                } else {
                    *state = State::Sql;
                }
            }
        }
        State::LineComment => {
            if ch == '\n' {
                *state = State::Sql;
            }
        }
        State::BlockComment(depth) => {
            if remaining.starts_with("/*") {
                *depth += 1;
                consumed = 2;
            } else if remaining.starts_with("*/") {
                *depth -= 1;
                consumed = 2;
                if *depth == 0 {
                    *state = State::Sql;
                }
            }
        }
        State::DollarQuote(tag) => {
            if remaining.starts_with(tag.as_str()) {
                consumed = tag.len();
                *state = State::Sql;
            }
        }
    }

    Ok(consumed)
}

/// The opening `$tag$` of a dollar-quoted string at the start of `remaining`.
fn dollar_quote(remaining: &str) -> Option<&str> {
    let end = remaining[1..].find('$')? + 2;
    let tag = &remaining[1..end - 1];
    let valid = tag.is_empty()
        || (tag.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));

    valid.then(|| &remaining[..end])
}

fn parse_binding(hole: &str, literal: &LitStr) -> syn::Result<Part> {
    let (capture, spread) = hole.strip_prefix("...").map_or((hole, false), |name| (name, true));
    let expression = syn::parse_str::<Expr>(capture).map_err(|_| binding_error(literal))?;
    if !is_field_path(&expression) {
        return Err(binding_error(literal));
    }
    if spread {
        return Ok(Part::Spread(expression));
    }

    Ok(Part::Value(expression))
}

fn binding_error(literal: &LitStr) -> syn::Error {
    error(literal, "SQL bindings must use {value}, {user.id} or {...values}")
}

fn error(literal: &LitStr, message: &str) -> syn::Error {
    syn::Error::new(literal.span(), message)
}

fn is_field_path(expression: &Expr) -> bool {
    match expression {
        Expr::Path(path) => path.qself.is_none() && path.path.get_ident().is_some(),
        Expr::Field(field) => is_field_path(&field.base),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expands(sql: &str) -> bool {
        let literal = LitStr::new(sql, Span::call_site());
        let input = syn::parse2(quote! { connection, #literal }).expect("the input parses");
        expand(&input).is_ok()
    }

    #[test]
    fn templates_reject_bindings_they_cannot_place_safely() {
        for sql in [
            "SELECT '{value}'",
            "SELECT \"{value}\"",
            "SELECT $$ {value} $$",
            "SELECT $tag$ {value} $tag$",
            "SELECT 1 -- {value}",
            "SELECT 1 /* outer /* nested */ {value} */",
            "SELECT {value + 1}",
            "SELECT {user.id()}",
            "SELECT {users[0].id}",
            "SELECT {module::value}",
            "SELECT {...users(name)}",
            "SELECT {value",
            "SELECT value}",
            "SELECT ?",
            "SELECT $1",
            "SELECT $name",
            "SELECT 'unclosed",
            "SELECT /* unclosed",
        ] {
            assert!(!expands(sql), "accepted an invalid template: {sql}");
        }
    }

    #[test]
    fn templates_accept_values_lists_and_literal_braces() {
        for sql in [
            "SELECT {value}, {...values}, {value}",
            "SELECT {user.id}, {user.profile.email}, {...user.roles}, {pair.0}",
            "SELECT '{{json}}', 'it''s quoted', {value}",
            "SELECT 'C:\\', {value}",
            "SELECT $tag$ {{literal}} $tag$, {value}",
            "SELECT $$ it's $$, {value}",
            "SELECT 1 /* outer /* nested */ comment */ + {value}",
            "SELECT 1 -- {{comment}}\n + {value}",
            "SELECT {{'a': 1}} AS s, list_transform([1, 2], x -> x + {value})",
            "SELECT #1 FROM t WHERE id = {value}",
        ] {
            assert!(expands(sql), "rejected a valid template: {sql}");
        }
    }
}
