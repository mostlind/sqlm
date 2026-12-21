use crate::syntax::SyntaxKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: SyntaxKind,
    pub text: &'a str,
    pub offset: usize,
}

pub fn lex(input: &str) -> Vec<Token<'_>> {
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut pos = 0;
    let mut tokens = Vec::new();

    while pos < n {
        let start = pos;
        let b = bytes[pos];

        // Whitespace
        if b.is_ascii_whitespace() {
            pos += 1;
            while pos < n && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            tokens.push(Token {
                kind: SyntaxKind::WHITESPACE,
                text: &input[start..pos],
                offset: start,
            });
            continue;
        }

        // Line comment: -- ...
        if b == b'-' && pos + 1 < n && bytes[pos + 1] == b'-' {
            pos += 2;
            while pos < n && bytes[pos] != b'\n' {
                pos += 1;
            }
            tokens.push(Token {
                kind: SyntaxKind::COMMENT,
                text: &input[start..pos],
                offset: start,
            });
            continue;
        }

        // Block comment: /* ... */
        if b == b'/' && pos + 1 < n && bytes[pos + 1] == b'*' {
            pos += 2;
            while pos + 1 < n && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                pos += 1;
            }
            if pos + 1 < n {
                pos += 2;
            } else {
                pos = n;
            }
            tokens.push(Token {
                kind: SyntaxKind::COMMENT,
                text: &input[start..pos],
                offset: start,
            });
            continue;
        }

        // Single-quoted string literal
        if b == b'\'' {
            pos += 1;
            while pos < n {
                if bytes[pos] == b'\'' {
                    if pos + 1 < n && bytes[pos + 1] == b'\'' {
                        pos += 2;
                    } else {
                        pos += 1;
                        break;
                    }
                } else {
                    pos += 1;
                }
            }
            tokens.push(Token {
                kind: SyntaxKind::STRING,
                text: &input[start..pos],
                offset: start,
            });
            continue;
        }

        // Double-quoted identifier
        if b == b'"' {
            pos += 1;
            while pos < n {
                if bytes[pos] == b'"' {
                    if pos + 1 < n && bytes[pos + 1] == b'"' {
                        pos += 2;
                    } else {
                        pos += 1;
                        break;
                    }
                } else {
                    pos += 1;
                }
            }
            tokens.push(Token {
                kind: SyntaxKind::QUOTED_IDENT,
                text: &input[start..pos],
                offset: start,
            });
            continue;
        }

        // Parameter: $ident or $1
        if b == b'$' {
            pos += 1;
            if pos < n && (bytes[pos].is_ascii_alphabetic() || bytes[pos] == b'_') {
                pos += 1;
                while pos < n && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                    pos += 1;
                }
                tokens.push(Token {
                    kind: SyntaxKind::PARAM,
                    text: &input[start..pos],
                    offset: start,
                });
            } else if pos < n && bytes[pos].is_ascii_digit() {
                while pos < n && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                tokens.push(Token {
                    kind: SyntaxKind::PARAM,
                    text: &input[start..pos],
                    offset: start,
                });
            } else {
                tokens.push(Token {
                    kind: SyntaxKind::ERROR,
                    text: &input[start..pos],
                    offset: start,
                });
            }
            continue;
        }

        // Number
        if b.is_ascii_digit() {
            pos += 1;
            while pos < n && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos + 1 < n && bytes[pos] == b'.' && bytes[pos + 1].is_ascii_digit() {
                pos += 1;
                while pos < n && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
            }
            tokens.push(Token {
                kind: SyntaxKind::NUMBER,
                text: &input[start..pos],
                offset: start,
            });
            continue;
        }

        // Identifier or keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            pos += 1;
            while pos < n && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                pos += 1;
            }
            let text = &input[start..pos];
            let kind = SyntaxKind::from_keyword(text).unwrap_or(SyntaxKind::IDENT);
            tokens.push(Token {
                kind,
                text,
                offset: start,
            });
            continue;
        }

        // Three-character operators
        if pos + 2 < n && &input[pos..pos + 3] == "..." {
            pos += 3;
            tokens.push(Token {
                kind: SyntaxKind::DOT_DOT_DOT,
                text: "...",
                offset: start,
            });
            continue;
        }

        // Two-character operators
        if pos + 1 < n {
            let two = &input[pos..pos + 2];
            let two_kind = match two {
                "::" => Some(SyntaxKind::COLON_COLON),
                ".." => Some(SyntaxKind::DOT_DOT),
                "<>" | "!=" => Some(SyntaxKind::NEQ),
                "<=" => Some(SyntaxKind::LTE),
                ">=" => Some(SyntaxKind::GTE),
                "||" => Some(SyntaxKind::DPIPE),
                _ => None,
            };
            if let Some(kind) = two_kind {
                pos += 2;
                tokens.push(Token {
                    kind,
                    text: two,
                    offset: start,
                });
                continue;
            }
        }

        // Single-character punctuation / operators
        let single_kind = match b {
            b'(' => Some(SyntaxKind::L_PAREN),
            b')' => Some(SyntaxKind::R_PAREN),
            b'[' => Some(SyntaxKind::L_BRACKET),
            b']' => Some(SyntaxKind::R_BRACKET),
            b'{' => Some(SyntaxKind::L_BRACE),
            b'}' => Some(SyntaxKind::R_BRACE),
            b',' => Some(SyntaxKind::COMMA),
            b';' => Some(SyntaxKind::SEMI),
            b'.' => Some(SyntaxKind::DOT),
            b'*' => Some(SyntaxKind::STAR),
            b'?' => Some(SyntaxKind::QUESTION),
            b'!' => Some(SyntaxKind::BANG),
            b':' => Some(SyntaxKind::COLON),
            b'=' => Some(SyntaxKind::EQ),
            b'<' => Some(SyntaxKind::LT),
            b'>' => Some(SyntaxKind::GT),
            b'+' => Some(SyntaxKind::PLUS),
            b'-' => Some(SyntaxKind::MINUS),
            b'/' => Some(SyntaxKind::SLASH),
            b'%' => Some(SyntaxKind::PERCENT),
            _ => None,
        };
        if let Some(kind) = single_kind {
            pos += 1;
            tokens.push(Token {
                kind,
                text: &input[start..pos],
                offset: start,
            });
            continue;
        }

        // Unknown UTF-8 char -> ERROR token (preserves lossless round-trip)
        let ch = input[pos..].chars().next().unwrap();
        pos += ch.len_utf8();
        tokens.push(Token {
            kind: SyntaxKind::ERROR,
            text: &input[start..pos],
            offset: start,
        });
    }

    tokens
}
