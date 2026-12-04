// Copyright 2026 JetSquirrel
// Adapted from DuckLocal/src/spec/syntax.rs (Apache-2.0)

//! The `.dash` text as tokens and as a tree.
//!
//! ```text
//! file    ::= block*
//! block   ::= IDENT STRING? "{" attr* "}"       query "name" { ... }, dashboard { ... }
//! attr    ::= IDENT "=" value
//! value   ::= STRING | HEREDOC | NUMBER | BOOL | ref
//! ref     ::= IDENT ("." IDENT)?                query.totals, channel
//! heredoc ::= "<<" IDENT "\n" ... "\n" IDENT    indented SQL, dedented
//! ```
//!
//! Newlines are whitespace outside heredocs. `#` and `//` comment to the end of the line.

#[derive(Debug, Clone, PartialEq)]
enum TokenKind {
    Ident(String),
    Str(String),
    Number(String),
    Heredoc(String),
    LBrace,
    RBrace,
    Equals,
    Dot,
}

#[derive(Debug, Clone, PartialEq)]
struct Token {
    kind: TokenKind,
    line: usize,
}

/// A parse failure and the line it was found on; parsing stops at the first.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct SyntaxError {
    pub line: usize,
    pub message: String,
}

impl SyntaxError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

fn lex(source: &str) -> Result<Vec<Token>, SyntaxError> {
    let mut tokens = Vec::new();
    let mut chars = source.chars().peekable();
    let mut line = 1;
    let push = |tokens: &mut Vec<Token>, kind, line| tokens.push(Token { kind, line });
    while let Some(&character) = chars.peek() {
        match character {
            '\n' => {
                line += 1;
                chars.next();
            }
            _ if character.is_whitespace() => {
                chars.next();
            }
            '#' => skip_line(&mut chars, &mut line),
            '/' => {
                chars.next();
                if chars.peek() != Some(&'/') {
                    return Err(SyntaxError::new(line, "A comment starts with // or #"));
                }
                skip_line(&mut chars, &mut line);
            }
            '{' | '}' | '=' | '.' => {
                chars.next();
                let kind = match character {
                    '{' => TokenKind::LBrace,
                    '}' => TokenKind::RBrace,
                    '=' => TokenKind::Equals,
                    _ => TokenKind::Dot,
                };
                push(&mut tokens, kind, line);
            }
            '"' => {
                chars.next();
                let text = string(&mut chars, line)?;
                push(&mut tokens, TokenKind::Str(text), line);
            }
            '<' => {
                chars.next();
                if chars.next() != Some('<') {
                    return Err(SyntaxError::new(line, "A heredoc starts with <<"));
                }
                let start = line;
                let text = heredoc(&mut chars, &mut line)?;
                push(&mut tokens, TokenKind::Heredoc(text), start);
            }
            _ if character.is_ascii_alphabetic() || character == '_' => {
                let word = take_while(&mut chars, |c| c.is_ascii_alphanumeric() || c == '_');
                push(&mut tokens, TokenKind::Ident(word), line);
            }
            _ if character.is_ascii_digit() || character == '-' => {
                let mut number = String::new();
                number.push(character);
                chars.next();
                number.push_str(&take_while(&mut chars, |c| c.is_ascii_digit() || c == '.'));
                if number.parse::<f64>().is_err() {
                    return Err(SyntaxError::new(line, format!("Not a number: {number}")));
                }
                push(&mut tokens, TokenKind::Number(number), line);
            }
            other => {
                return Err(SyntaxError::new(
                    line,
                    format!("Unexpected character {other:?}"),
                ));
            }
        }
    }
    Ok(tokens)
}

fn skip_line(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, line: &mut usize) {
    for character in chars.by_ref() {
        if character == '\n' {
            *line += 1;
            break;
        }
    }
}

fn take_while(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    keep: impl Fn(char) -> bool,
) -> String {
    let mut word = String::new();
    while let Some(&character) = chars.peek() {
        if !keep(character) {
            break;
        }
        word.push(character);
        chars.next();
    }
    word
}

fn string(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    line: usize,
) -> Result<String, SyntaxError> {
    let mut text = String::new();
    while let Some(character) = chars.next() {
        match character {
            '"' => return Ok(text),
            '\n' => {
                return Err(SyntaxError::new(
                    line,
                    "A string ends on its line; use a heredoc for long text",
                ));
            }
            '\\' => match chars.next() {
                Some('n') => text.push('\n'),
                Some('t') => text.push('\t'),
                Some('"') => text.push('"'),
                Some('\\') => text.push('\\'),
                other => {
                    return Err(SyntaxError::new(
                        line,
                        format!("Unknown escape \\{}", other.unwrap_or(' ')),
                    ));
                }
            },
            other => text.push(other),
        }
    }
    Err(SyntaxError::new(line, "Unterminated string"))
}

/// The lines up to one that is the delimiter alone, without the closing
/// line's indentation, so SQL can sit at the block's indent.
fn heredoc(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    line: &mut usize,
) -> Result<String, SyntaxError> {
    let start = *line;
    let delimiter = take_while(chars, |c| c.is_ascii_alphanumeric() || c == '_');
    if delimiter.is_empty() {
        return Err(SyntaxError::new(
            start,
            "A heredoc needs a delimiter: <<SQL",
        ));
    }
    let rest = take_while(chars, |c| c != '\n');
    if !rest.trim().is_empty() {
        return Err(SyntaxError::new(
            start,
            "Nothing may follow a heredoc's delimiter on its line",
        ));
    }
    chars.next();
    *line += 1;
    let mut lines: Vec<String> = Vec::new();
    loop {
        let text = take_while(chars, |c| c != '\n');
        let ended = chars.next().is_none();
        if text.trim() == delimiter {
            let indent = text.len() - text.trim_start().len();
            let dedented = lines
                .iter()
                .map(|content| {
                    let leading = content.len() - content.trim_start().len();
                    content
                        .get(leading.min(indent)..)
                        .unwrap_or(content)
                        .to_owned()
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !ended {
                *line += 1;
            }
            return Ok(dedented);
        }
        if ended {
            return Err(SyntaxError::new(
                start,
                format!("Unterminated heredoc: no line is {delimiter} alone"),
            ));
        }
        *line += 1;
        lines.push(text);
    }
}

/// A file is blocks; a block is attributes.
#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: String,
    /// `None` for an unnamed block such as `dashboard { ... }`.
    pub name: Option<String>,
    pub line: usize,
    pub attrs: Vec<Attr>,
}

impl Block {
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|attr| attr.name == name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attr {
    pub name: String,
    pub line: usize,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Heredoc(String),
    Number(String),
    Bool(bool),
    /// `query.totals` is two segments; a bare `channel` is one.
    Ref(Vec<String>),
}

pub fn parse(source: &str) -> Result<File, SyntaxError> {
    let tokens = lex(source)?;
    let mut position = 0;
    let mut blocks = Vec::new();
    while position < tokens.len() {
        let (block, next) = parse_block(&tokens, position)?;
        blocks.push(block);
        position = next;
    }
    Ok(File { blocks })
}

fn line_at(tokens: &[Token], position: usize) -> usize {
    tokens
        .get(position)
        .or_else(|| tokens.last())
        .map_or(1, |token| token.line)
}

fn parse_block(tokens: &[Token], position: usize) -> Result<(Block, usize), SyntaxError> {
    let Some(Token {
        kind: TokenKind::Ident(kind),
        line,
    }) = tokens.get(position)
    else {
        return Err(SyntaxError::new(
            line_at(tokens, position),
            "A file is blocks: query \"name\" { ... }",
        ));
    };
    let mut next = position + 1;
    let name = match tokens.get(next).map(|token| &token.kind) {
        Some(TokenKind::Str(name)) => {
            next += 1;
            Some(name.clone())
        }
        Some(_) | None => None,
    };
    if tokens.get(next).map(|token| &token.kind) != Some(&TokenKind::LBrace) {
        return Err(SyntaxError::new(
            line_at(tokens, next),
            format!("Expected {{ after `{kind}`"),
        ));
    }
    next += 1;
    let mut attrs = Vec::new();
    loop {
        match tokens.get(next) {
            None => {
                return Err(SyntaxError::new(
                    *line,
                    format!("Block `{kind}` is never closed"),
                ));
            }
            Some(Token {
                kind: TokenKind::RBrace,
                ..
            }) => {
                let block = Block {
                    kind: kind.clone(),
                    name,
                    line: *line,
                    attrs,
                };
                return Ok((block, next + 1));
            }
            Some(Token {
                kind: TokenKind::Ident(attr),
                line: attr_line,
            }) => {
                if tokens.get(next + 1).map(|token| &token.kind) != Some(&TokenKind::Equals) {
                    return Err(SyntaxError::new(
                        *attr_line,
                        format!("Expected = after `{attr}`"),
                    ));
                }
                let (value, after) = parse_value(tokens, next + 2, *attr_line)?;
                attrs.push(Attr {
                    name: attr.clone(),
                    line: *attr_line,
                    value,
                });
                next = after;
            }
            Some(token) => {
                return Err(SyntaxError::new(
                    token.line,
                    "An attribute is a name, =, and a value",
                ));
            }
        }
    }
}

fn parse_value(
    tokens: &[Token],
    position: usize,
    line: usize,
) -> Result<(Value, usize), SyntaxError> {
    let Some(token) = tokens.get(position) else {
        return Err(SyntaxError::new(line, "Expected a value after ="));
    };
    let value = match &token.kind {
        TokenKind::Str(text) => Value::Str(text.clone()),
        TokenKind::Heredoc(text) => Value::Heredoc(text.clone()),
        TokenKind::Number(text) => Value::Number(text.clone()),
        TokenKind::Ident(word) if word == "true" => Value::Bool(true),
        TokenKind::Ident(word) if word == "false" => Value::Bool(false),
        TokenKind::Ident(word) => {
            let mut segments = vec![word.clone()];
            let mut next = position + 1;
            while tokens.get(next).map(|token| &token.kind) == Some(&TokenKind::Dot) {
                let Some(TokenKind::Ident(segment)) = tokens.get(next + 1).map(|token| &token.kind)
                else {
                    return Err(SyntaxError::new(
                        token.line,
                        "A reference is names joined by dots: query.totals",
                    ));
                };
                segments.push(segment.clone());
                next += 2;
            }
            return Ok((Value::Ref(segments), next));
        }
        TokenKind::LBrace | TokenKind::RBrace | TokenKind::Equals | TokenKind::Dot => {
            return Err(SyntaxError::new(token.line, "Expected a value after ="));
        }
    };
    Ok((value, position + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_blocks_heredocs_and_references() {
        let file = parse(
            "// a dashboard\ndashboard {\n  title = \"Orders\"\n}\n\nquery \"totals\" {\n  sql = <<SQL\n    select 1 as n\n      from t\n    SQL\n  connection = \"pg\"\n}\nplot \"n\" {\n  type = \"card\"\n  query = query.totals\n  value = n\n  width = 3\n  live = true\n}\n",
        )
        .unwrap();
        assert_eq!(file.blocks.len(), 3);
        assert_eq!(file.blocks[0].name, None);
        let query = &file.blocks[1];
        assert_eq!(query.name.as_deref(), Some("totals"));
        assert_eq!(
            query.attr("sql").unwrap().value,
            Value::Heredoc("select 1 as n\n  from t".into())
        );
        assert_eq!(query.attr("connection").unwrap().line, 11);
        let plot = &file.blocks[2];
        assert_eq!(
            plot.attr("query").unwrap().value,
            Value::Ref(vec!["query".into(), "totals".into()])
        );
        assert_eq!(plot.attr("width").unwrap().value, Value::Number("3".into()));
        assert_eq!(plot.attr("live").unwrap().value, Value::Bool(true));
        assert_eq!(plot.line, 13);
    }

    #[test]
    fn says_where_the_text_is_wrong() {
        let error = |text: &str| parse(text).unwrap_err();
        assert_eq!(error("query \"a\" {\n  sql = \"x\n}").line, 2);
        assert!(error("query \"a\" {").message.contains("never closed"));
        assert!(
            error("query \"a\" { sql = <<SQL\nselect 1\n}")
                .message
                .contains("Unterminated")
        );
        assert!(error("query \"a\" { sql }").message.contains("Expected ="));
        assert!(error("@").message.contains("Unexpected"));
    }
}
