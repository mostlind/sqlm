use rowan::{Checkpoint, GreenNodeBuilder, TextRange, TextSize};

use crate::diagnostic::Diagnostic;
use crate::lexer::{Token, lex};
use crate::syntax::{SyntaxKind, SyntaxNode};

pub struct ParseResult {
    pub syntax: SyntaxNode,
    pub errors: Vec<Diagnostic>,
}

pub fn parse_sqlm(input: &str) -> ParseResult {
    let tokens = lex(input);
    let mut parser = Parser::new(&tokens, input.len());
    parser.parse_source_file();
    parser.finish()
}

pub fn parse_schema_sql(input: &str) -> ParseResult {
    let tokens = lex(input);
    let mut parser = Parser::new(&tokens, input.len());
    parser.parse_schema_file();
    parser.finish()
}

struct Parser<'a> {
    tokens: &'a [Token<'a>],
    pos: usize,
    input_len: usize,
    builder: GreenNodeBuilder<'static>,
    errors: Vec<Diagnostic>,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token<'a>], input_len: usize) -> Self {
        Self {
            tokens,
            pos: 0,
            input_len,
            builder: GreenNodeBuilder::new(),
            errors: Vec::new(),
        }
    }

    fn finish(self) -> ParseResult {
        let green = self.builder.finish();
        ParseResult {
            syntax: SyntaxNode::new_root(green),
            errors: self.errors,
        }
    }

    fn skip_trivia(&mut self) {
        while let Some(tok) = self.tokens.get(self.pos) {
            if tok.kind.is_trivia() {
                self.builder.token(tok.kind.into(), tok.text);
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_nth_non_trivia(&self, n: usize) -> Option<Token<'a>> {
        let mut idx = self.pos;
        let mut seen = 0;
        while let Some(&tok) = self.tokens.get(idx) {
            if !tok.kind.is_trivia() {
                if seen == n {
                    return Some(tok);
                }
                seen += 1;
            }
            idx += 1;
        }
        None
    }

    fn current(&self) -> Option<SyntaxKind> {
        self.peek_nth_non_trivia(0).map(|t| t.kind)
    }

    fn current_text(&self) -> Option<&'a str> {
        self.peek_nth_non_trivia(0).map(|t| t.text)
    }

    fn peek(&self) -> Option<SyntaxKind> {
        self.peek_nth_non_trivia(1).map(|t| t.kind)
    }

    fn at(&self, kind: SyntaxKind) -> bool {
        self.current() == Some(kind)
    }

    fn at_eof(&self) -> bool {
        self.current().is_none()
    }

    fn at_word(&self, word: &str) -> bool {
        self.peek_nth_non_trivia(0)
            .is_some_and(|t| t.text.eq_ignore_ascii_case(word))
    }

    fn eat_word(&mut self, word: &str) -> bool {
        if self.at_word(word) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn at_lock_clause_start(&self) -> bool {
        if !self.at_word("for") {
            return false;
        }
        self.peek_nth_non_trivia(1).is_some_and(|t| {
            t.text.eq_ignore_ascii_case("update")
                || t.text.eq_ignore_ascii_case("share")
                || t.text.eq_ignore_ascii_case("no")
                || t.text.eq_ignore_ascii_case("key")
        })
    }

    fn current_range(&self) -> TextRange {
        if let Some(tok) = self.peek_nth_non_trivia(0) {
            let start = TextSize::from(tok.offset as u32);
            let end = TextSize::from((tok.offset + tok.text.len()) as u32);
            TextRange::new(start, end)
        } else {
            let eof = TextSize::from(self.input_len as u32);
            TextRange::new(eof, eof)
        }
    }

    fn error(&mut self, msg: impl Into<String>) {
        let range = self.current_range();
        self.errors.push(Diagnostic::error(msg, range));
    }

    fn bump(&mut self) {
        self.skip_trivia();
        if let Some(tok) = self.tokens.get(self.pos) {
            self.builder.token(tok.kind.into(), tok.text);
            self.pos += 1;
        }
    }

    fn eat(&mut self, kind: SyntaxKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: SyntaxKind, label: &str) -> bool {
        if self.eat(kind) {
            true
        } else {
            self.error(format!("Expected {label}"));
            false
        }
    }

    fn bump_error(&mut self, msg: impl Into<String>) {
        self.skip_trivia();
        self.error(msg);
        if self.pos < self.tokens.len() {
            self.builder.start_node(SyntaxKind::ERROR.into());
            let tok = self.tokens[self.pos];
            self.builder.token(tok.kind.into(), tok.text);
            self.pos += 1;
            self.builder.finish_node();
        }
    }

    fn at_ident(&self) -> bool {
        self.current().is_some_and(SyntaxKind::is_soft_ident)
    }

    fn eat_ident(&mut self) -> bool {
        if self.at_ident() {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_ident(&mut self, what: &str) -> bool {
        if self.eat_ident() {
            true
        } else {
            self.error(format!("Expected {what}"));
            false
        }
    }

    fn expect_ident_or_keyword(&mut self, what: &str) -> bool {
        if self.current().is_some_and(SyntaxKind::is_ident_or_keyword) {
            self.bump();
            true
        } else {
            self.error(format!("Expected {what}"));
            false
        }
    }

    fn at_top_level_start(&self) -> bool {
        matches!(
            self.current(),
            Some(
                SyntaxKind::FROM_KW
                    | SyntaxKind::EXPORT_KW
                    | SyntaxKind::FN_KW
                    | SyntaxKind::EXPR_KW
                    | SyntaxKind::QUERY_KW
                    | SyntaxKind::MUT_KW
            )
        )
    }

    // =========================================================================
    // Top-level .sqlm file
    // =========================================================================

    fn parse_source_file(&mut self) {
        self.builder.start_node(SyntaxKind::SOURCE_FILE.into());
        let mut seen_def = false;

        while !self.at_eof() {
            match self.current() {
                Some(SyntaxKind::FROM_KW) => {
                    if seen_def {
                        self.error("from ... import/export statements must appear before definitions");
                    }
                    self.parse_import_stmt();
                }
                Some(SyntaxKind::REQUIRES_KW) => {
                    seen_def = true;
                    self.parse_requires_table_item();
                }
                Some(SyntaxKind::EXTERN_KW) => {
                    seen_def = true;
                    self.parse_extern_item();
                }
                Some(SyntaxKind::EXPORT_KW) if self.peek() == Some(SyntaxKind::EXTERN_KW) => {
                    seen_def = true;
                    self.parse_extern_item();
                }
                Some(
                    SyntaxKind::EXPORT_KW
                    | SyntaxKind::FN_KW
                    | SyntaxKind::EXPR_KW
                    | SyntaxKind::QUERY_KW
                    | SyntaxKind::MUT_KW,
                ) => {
                    seen_def = true;
                    self.parse_def_item();
                }
                Some(SyntaxKind::SEMI) => {
                    self.bump();
                }
                _ => {
                    self.bump_error("Expected 'from', 'export', 'fn', 'expr', 'query', or 'mut'");
                }
            }
        }

        self.skip_trivia();
        self.builder.finish_node();
    }

    fn parse_import_stmt(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::IMPORT_STMT.into());
        self.bump(); // from
        self.expect(SyntaxKind::STRING, "module path string");
        let is_export = if self.eat(SyntaxKind::IMPORT_KW) {
            false
        } else if self.eat(SyntaxKind::EXPORT_KW) {
            true
        } else {
            self.error("Expected 'import' or 'export'");
            false
        };

        if is_export && self.eat(SyntaxKind::STAR) {
            self.error("Wildcard re-exports ('export *') are not supported in v1");
            self.expect(SyntaxKind::SEMI, "';'");
            self.builder.finish_node();
            return;
        }

        loop {
            if self.current().is_some_and(SyntaxKind::is_ident_or_keyword) {
                self.skip_trivia();
                self.builder.start_node(SyntaxKind::IMPORT_ITEM.into());
                self.bump(); // name
                if self.eat(SyntaxKind::AS_KW) {
                    self.expect_ident_or_keyword(if is_export {
                        "export alias"
                    } else {
                        "import alias"
                    });
                }
                self.builder.finish_node();
            } else {
                self.error(if is_export {
                    "Expected exported function name"
                } else {
                    "Expected imported function name"
                });
                break;
            }
            if !self.eat(SyntaxKind::COMMA) {
                break;
            }
        }

        self.expect(SyntaxKind::SEMI, "';'");
        self.builder.finish_node();
    }

    fn parse_requires_table_item(&mut self) {
        self.skip_trivia();
        self.builder
            .start_node(SyntaxKind::REQUIRES_TABLE_ITEM.into());
        self.expect(SyntaxKind::REQUIRES_KW, "'requires'");
        self.expect(SyntaxKind::TABLE_KW, "'table'");
        self.expect_ident("table name");
        if self.eat(SyntaxKind::DOT) {
            self.expect_ident("table name after '.'");
        }
        if self.expect(SyntaxKind::L_BRACE, "'{'") {
            while !self.at(SyntaxKind::R_BRACE) && !self.at_eof() {
                self.skip_trivia();
                self.builder.start_node(SyntaxKind::TABLE_TYPE_COL.into());
                if self.expect_ident_or_keyword("column name") {
                    self.parse_type_ref();
                    if !self.eat(SyntaxKind::BANG) {
                        self.eat(SyntaxKind::QUESTION);
                    }
                } else if !self.at(SyntaxKind::COMMA) && !self.at(SyntaxKind::R_BRACE) && !self.at_eof() {
                    self.bump();
                }
                self.builder.finish_node();
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
            self.expect(SyntaxKind::R_BRACE, "'}'");
        }
        self.expect(SyntaxKind::SEMI, "';'");
        self.builder.finish_node();
    }

    fn parse_extern_item(&mut self) {
        self.skip_trivia();
        let after_extern = if self.at(SyntaxKind::EXPORT_KW) {
            self.peek_nth_non_trivia(2).map(|t| t.kind)
        } else {
            self.peek()
        };

        if after_extern == Some(SyntaxKind::TYPE_KW) {
            self.builder.start_node(SyntaxKind::EXTERN_TYPE_ITEM.into());
            self.eat(SyntaxKind::EXPORT_KW);
            self.expect(SyntaxKind::EXTERN_KW, "'extern'");
            self.expect(SyntaxKind::TYPE_KW, "'type'");
            self.expect_ident("extern type name");
            self.expect(SyntaxKind::SEMI, "';'");
            self.builder.finish_node();
            return;
        }

        self.builder.start_node(SyntaxKind::EXTERN_ITEM.into());
        self.eat(SyntaxKind::EXPORT_KW);
        self.expect(SyntaxKind::EXTERN_KW, "'extern'");

        // Optional modifiers: strict, immutable | stable | volatile
        while matches!(
            self.current(),
            Some(
                SyntaxKind::STRICT_KW
                    | SyntaxKind::IMMUTABLE_KW
                    | SyntaxKind::STABLE_KW
                    | SyntaxKind::VOLATILE_KW
            )
        ) {
            self.bump();
        }

        match self.current() {
            Some(
                SyntaxKind::EXPR_KW
                | SyntaxKind::AGG_KW
                | SyntaxKind::WINDOW_KW
                | SyntaxKind::FN_KW,
            ) => self.bump(),
            _ => self.error("Expected 'expr', 'agg', 'window', or 'fn' in extern declaration"),
        }

        self.expect_ident_or_keyword("extern function name");

        // Optional type parameter list: <T, U: nonarray, C: compatible>
        if self.at(SyntaxKind::LT) {
            self.parse_type_param_list();
        }

        self.parse_param_list();
        self.expect(SyntaxKind::RETURNS_KW, "'returns'");
        self.parse_extern_return();
        self.expect(SyntaxKind::SEMI, "';'");
        self.builder.finish_node();
    }

    fn parse_type_param_list(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::TYPE_PARAM_LIST.into());
        self.expect(SyntaxKind::LT, "'<'");
        if !self.at(SyntaxKind::GT) && !self.at_eof() {
            loop {
                self.skip_trivia();
                self.builder.start_node(SyntaxKind::TYPE_PARAM.into());
                if self.expect_ident("type parameter name") {
                    if self.eat(SyntaxKind::COLON) {
                        self.expect_ident("type parameter constraint");
                    }
                } else if !self.at(SyntaxKind::COMMA) && !self.at(SyntaxKind::GT) && !self.at_eof() {
                    self.bump();
                }
                self.builder.finish_node();
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
        }
        self.expect(SyntaxKind::GT, "'>'");
        self.builder.finish_node();
    }

    fn parse_extern_return(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::EXTERN_RETURN.into());
        if self.at(SyntaxKind::TABLE_KW) {
            self.parse_table_type_ref();
        } else {
            self.parse_type_ref();
            if !self.eat(SyntaxKind::BANG) {
                self.eat(SyntaxKind::QUESTION);
            }
        }
        self.builder.finish_node();
    }

    fn parse_def_item(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::DEF_ITEM.into());

        let has_export = self.eat(SyntaxKind::EXPORT_KW);
        let is_expr = match self.current() {
            Some(SyntaxKind::FN_KW) => {
                self.bump();
                false
            }
            Some(SyntaxKind::EXPR_KW) => {
                self.bump();
                true
            }
            Some(SyntaxKind::QUERY_KW | SyntaxKind::MUT_KW) => {
                if has_export {
                    self.error("'export' is only valid on 'fn' or 'expr'");
                }
                self.bump();
                // Optional contextual `one` modifier (`query one foo(...)` / `mut one foo(...)`)
                if self
                    .current_text()
                    .is_some_and(|t| t.eq_ignore_ascii_case("one"))
                    && self.peek().is_some_and(SyntaxKind::is_soft_ident)
                {
                    self.bump();
                }
                false
            }
            _ => {
                self.error("Expected 'fn', 'expr', 'query', or 'mut'");
                self.builder.finish_node();
                return;
            }
        };

        self.expect_ident("definition name");
        self.parse_param_list();
        self.expect(SyntaxKind::AS_KW, "'as'");

        if self.expect(SyntaxKind::L_PAREN, "'('") {
            if !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
                if is_expr {
                    self.parse_expr();
                } else {
                    self.parse_stmt();
                }
            } else if is_expr {
                self.error("Expected SQL expression in expr body");
            } else {
                self.error("Expected SQL statement in definition body");
            }
            // Recover to matching ')' if trailing garbage exists
            while !self.at(SyntaxKind::R_PAREN)
                && !self.at(SyntaxKind::SEMI)
                && !self.at_top_level_start()
                && !self.at_eof()
            {
                self.bump_error("Unexpected token in definition body");
            }
            self.expect(SyntaxKind::R_PAREN, "')'");
        }

        self.expect(SyntaxKind::SEMI, "';'");
        self.builder.finish_node();
    }

    fn parse_param_list(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::PARAM_LIST.into());
        if self.expect(SyntaxKind::L_PAREN, "'('") {
            while !self.at(SyntaxKind::R_PAREN)
                && !self.at(SyntaxKind::AS_KW)
                && !self.at_eof()
            {
                self.parse_param_def();
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
            self.expect(SyntaxKind::R_PAREN, "')'");
        }
        self.builder.finish_node();
    }

    fn parse_param_def(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::PARAM_DEF.into());
        self.eat(SyntaxKind::DOT_DOT_DOT);
        if self.expect(SyntaxKind::PARAM, "parameter name starting with '$'") {
            if self.at(SyntaxKind::TABLE_KW) {
                self.parse_table_type_ref();
            } else {
                self.parse_type_ref();
                self.eat(SyntaxKind::QUESTION);
            }
        } else if !self.at(SyntaxKind::COMMA) && !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
            self.bump();
        }
        self.builder.finish_node();
    }

    fn parse_table_type_ref(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::TABLE_TYPE_REF.into());
        self.bump(); // table
        if self.eat(SyntaxKind::L_BRACE) {
            while !self.at(SyntaxKind::R_BRACE)
                && !self.at(SyntaxKind::R_PAREN)
                && !self.at_eof()
            {
                if self.eat(SyntaxKind::DOT_DOT) {
                    self.eat(SyntaxKind::COMMA);
                    break;
                }
                self.builder.start_node(SyntaxKind::TABLE_TYPE_COL.into());
                if self.expect_ident_or_keyword("column name") {
                    self.parse_type_ref();
                    if !self.eat(SyntaxKind::BANG) {
                        self.eat(SyntaxKind::QUESTION);
                    }
                } else if !self.at(SyntaxKind::COMMA)
                    && !self.at(SyntaxKind::R_BRACE)
                    && !self.at_eof()
                {
                    self.bump();
                }
                self.builder.finish_node();
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
            self.expect(SyntaxKind::R_BRACE, "'}'");
        }
        self.builder.finish_node();
    }

    fn parse_type_ref(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::TYPE_REF.into());
        if self.at_ident() {
            let first = self.current_text().unwrap_or("").to_ascii_lowercase();
            self.bump();
            // Multi-word Postgres types:
            // double precision, character varying, bit varying, timestamp [with|without] time zone, time [with|without] time zone
            if first == "double" && self.current_text().is_some_and(|t| t.eq_ignore_ascii_case("precision")) {
                self.bump();
            } else if first == "character" && self.current_text().is_some_and(|t| t.eq_ignore_ascii_case("varying")) {
                self.bump();
            } else if first == "bit" && self.current_text().is_some_and(|t| t.eq_ignore_ascii_case("varying")) {
                self.bump();
            } else if matches!(first.as_str(), "timestamp" | "time") {
                if self.at(SyntaxKind::WITH_KW)
                    || self.current_text().is_some_and(|t| t.eq_ignore_ascii_case("without"))
                {
                    self.bump(); // with / without
                    if self.current_text().is_some_and(|t| t.eq_ignore_ascii_case("time")) {
                        self.bump();
                    }
                    if self.current_text().is_some_and(|t| t.eq_ignore_ascii_case("zone")) {
                        self.bump();
                    }
                }
            }
            // Optional precision/scale: numeric(10, 2), varchar(255)
            if self.eat(SyntaxKind::L_PAREN) {
                while !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
                    self.bump();
                }
                self.expect(SyntaxKind::R_PAREN, "')'");
            }
            // Optional array brackets: text[], integer[][]
            while self.eat(SyntaxKind::L_BRACKET) {
                self.expect(SyntaxKind::R_BRACKET, "']'");
            }
        } else {
            self.error("Expected type name");
        }
        self.builder.finish_node();
    }

    // =========================================================================
    // SQL statements
    // =========================================================================

    fn parse_stmt(&mut self) {
        let checkpoint = self.builder.checkpoint();
        let has_with = self.at(SyntaxKind::WITH_KW);
        if has_with {
            self.parse_with_clause();
        }

        match self.current() {
            Some(SyntaxKind::SELECT_KW | SyntaxKind::FROM_KW) => {
                self.parse_select_stmt_with_checkpoint(checkpoint);
                while matches!(
                    self.current(),
                    Some(SyntaxKind::UNION_KW | SyntaxKind::INTERSECT_KW | SyntaxKind::EXCEPT_KW)
                ) {
                    self.builder
                        .start_node_at(checkpoint, SyntaxKind::SET_OP_STMT.into());
                    self.bump(); // union / intersect / except
                    self.eat(SyntaxKind::ALL_KW);
                    self.eat(SyntaxKind::DISTINCT_KW);
                    let rhs_cp = self.builder.checkpoint();
                    if matches!(
                        self.current(),
                        Some(SyntaxKind::SELECT_KW | SyntaxKind::FROM_KW)
                    ) {
                        self.parse_select_stmt_with_checkpoint(rhs_cp);
                    } else {
                        self.error("Expected SELECT or FROM after set operator");
                    }
                    if self.at(SyntaxKind::ORDER_KW) {
                        self.parse_order_by_clause();
                    }
                    if self.at(SyntaxKind::LIMIT_KW) {
                        self.parse_limit_clause();
                    }
                    if self.at(SyntaxKind::OFFSET_KW) {
                        self.parse_offset_clause();
                    }
                    self.builder.finish_node();
                }
            }
            Some(SyntaxKind::UPDATE_KW) => {
                self.parse_update_stmt_with_checkpoint(checkpoint);
            }
            Some(SyntaxKind::DELETE_KW) => {
                self.parse_delete_stmt_with_checkpoint(checkpoint);
            }
            Some(SyntaxKind::INSERT_KW) => {
                self.parse_insert_stmt_with_checkpoint(checkpoint);
            }
            _ => {
                self.error("Expected SQL statement ('select', 'from', 'update', 'delete', or 'insert')");
            }
        }
    }

    fn parse_with_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::WITH_CLAUSE.into());
        self.bump(); // with
        self.eat(SyntaxKind::RECURSIVE_KW);

        loop {
            self.parse_cte();
            if !self.eat(SyntaxKind::COMMA) {
                break;
            }
        }

        self.builder.finish_node();
    }

    fn parse_cte(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::CTE.into());
        self.expect_ident("CTE name");
        self.expect(SyntaxKind::AS_KW, "'as'");

        if self.eat(SyntaxKind::NOT_KW) {
            self.expect(SyntaxKind::MATERIALIZED_KW, "'materialized'");
        } else {
            self.eat(SyntaxKind::MATERIALIZED_KW);
        }

        if self.at(SyntaxKind::L_PAREN) {
            self.bump(); // (
            self.parse_stmt();
            self.expect(SyntaxKind::R_PAREN, "')'");
        } else if self.at_ident() && self.peek() == Some(SyntaxKind::L_PAREN) {
            // Bare function call: `with s as materialized spend_by_user(...)`
            self.parse_call_expr();
        } else {
            self.error("Expected '(' or function call in WITH binding");
        }

        self.builder.finish_node();
    }

    fn parse_select_stmt_with_checkpoint(&mut self, checkpoint: Checkpoint) {
        self.skip_trivia();
        self.builder
            .start_node_at(checkpoint, SyntaxKind::SELECT_STMT.into());

        if self.at(SyntaxKind::FROM_KW) {
            // From-first clause order:
            // Supports both evaluation order (`FROM ... WHERE ... GROUP BY ... HAVING ... SELECT ...`)
            // and moved-FROM order (`FROM ... SELECT ... WHERE ... GROUP BY ... HAVING ...`).
            self.parse_from_clause();
            self.parse_joins();

            let mut saw_where = false;
            let mut saw_group = false;
            let mut saw_having = false;

            if self.at(SyntaxKind::WHERE_KW) {
                saw_where = true;
                self.parse_where_clause();
            }
            if self.at(SyntaxKind::GROUP_KW) {
                saw_group = true;
                self.parse_group_by_clause();
            }
            if self.at(SyntaxKind::HAVING_KW) {
                saw_having = true;
                self.parse_having_clause();
            }
            let mut saw_select = false;
            if self.at(SyntaxKind::SELECT_KW) {
                saw_select = true;
                self.parse_select_clause();
            }
            if !saw_where && self.at(SyntaxKind::WHERE_KW) {
                self.parse_where_clause();
            }
            if !saw_group && self.at(SyntaxKind::GROUP_KW) {
                self.parse_group_by_clause();
            }
            if !saw_having && self.at(SyntaxKind::HAVING_KW) {
                self.parse_having_clause();
            }
            if self.at(SyntaxKind::ORDER_KW) {
                self.parse_order_by_clause();
            }
            if self.at(SyntaxKind::LIMIT_KW) {
                self.parse_limit_clause();
            }
            if self.at(SyntaxKind::OFFSET_KW) {
                self.parse_offset_clause();
            }
            if !saw_select && self.at(SyntaxKind::SELECT_KW) {
                saw_select = true;
                self.parse_select_clause();
            }
            if self.at_lock_clause_start() {
                self.parse_lock_clause();
            }
            if !saw_select && self.at(SyntaxKind::SELECT_KW) {
                self.parse_select_clause();
            }
        } else {
            // Standard SQL order:
            // SELECT ... [FROM ... [JOINs]] [WHERE] [GROUP BY] [HAVING] [ORDER BY] [LIMIT] [OFFSET] [FOR ...]
            self.parse_select_clause();
            if self.at(SyntaxKind::FROM_KW) {
                self.parse_from_clause();
                self.parse_joins();
            }
            if self.at(SyntaxKind::WHERE_KW) {
                self.parse_where_clause();
            }
            if self.at(SyntaxKind::GROUP_KW) {
                self.parse_group_by_clause();
            }
            if self.at(SyntaxKind::HAVING_KW) {
                self.parse_having_clause();
            }
            if self.at(SyntaxKind::ORDER_KW) {
                self.parse_order_by_clause();
            }
            if self.at(SyntaxKind::LIMIT_KW) {
                self.parse_limit_clause();
            }
            if self.at(SyntaxKind::OFFSET_KW) {
                self.parse_offset_clause();
            }
            if self.at_lock_clause_start() {
                self.parse_lock_clause();
            }
        }

        self.builder.finish_node();
    }

    fn parse_select_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::SELECT_CLAUSE.into());
        self.bump(); // select
        if self.eat(SyntaxKind::DISTINCT_KW) {
            if self.at(SyntaxKind::ON_KW) {
                self.skip_trivia();
                self.builder
                    .start_node(SyntaxKind::DISTINCT_ON_CLAUSE.into());
                self.bump(); // on
                if self.expect(SyntaxKind::L_PAREN, "'('") {
                    loop {
                        self.parse_expr();
                        if !self.eat(SyntaxKind::COMMA) {
                            break;
                        }
                    }
                    self.expect(SyntaxKind::R_PAREN, "')'");
                }
                self.builder.finish_node();
            }
        } else {
            self.eat(SyntaxKind::ALL_KW);
        }

        if self.at_clause_boundary() || self.at(SyntaxKind::R_PAREN) || self.at(SyntaxKind::SEMI) || self.at_eof() {
            self.error("Expected projection expression after SELECT");
        } else {
            loop {
                self.parse_select_item();
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
        }

        self.builder.finish_node();
    }

    fn parse_select_item(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::SELECT_ITEM.into());

        if self.at(SyntaxKind::STAR) {
            self.builder.start_node(SyntaxKind::STAR_EXPR.into());
            self.bump();
            self.builder.finish_node();
        } else {
            self.parse_expr();
            if self.eat(SyntaxKind::AS_KW) {
                self.expect_ident("column alias");
            } else if self.at_alias_ident() {
                self.bump();
            }
        }

        self.builder.finish_node();
    }

    fn parse_from_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::FROM_CLAUSE.into());
        self.bump(); // from
        self.parse_table_factor();
        while self.eat(SyntaxKind::COMMA) {
            self.parse_table_factor();
        }
        self.builder.finish_node();
    }

    fn at_join_start(&self) -> bool {
        matches!(
            self.current(),
            Some(
                SyntaxKind::JOIN_KW
                    | SyntaxKind::INNER_KW
                    | SyntaxKind::LEFT_KW
                    | SyntaxKind::RIGHT_KW
                    | SyntaxKind::FULL_KW
                    | SyntaxKind::CROSS_KW
            )
        )
    }

    fn parse_joins(&mut self) {
        while self.at_join_start() {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::JOIN_CLAUSE.into());
            match self.current() {
                Some(SyntaxKind::INNER_KW | SyntaxKind::CROSS_KW) => {
                    self.bump();
                }
                Some(SyntaxKind::LEFT_KW | SyntaxKind::RIGHT_KW | SyntaxKind::FULL_KW) => {
                    self.bump();
                    self.eat(SyntaxKind::OUTER_KW);
                }
                _ => {}
            }
            self.expect(SyntaxKind::JOIN_KW, "'join'");
            self.parse_table_factor();
            if self.eat(SyntaxKind::ON_KW) {
                self.parse_expr();
            }
            self.builder.finish_node();
        }
    }

    fn parse_table_factor(&mut self) {
        self.skip_trivia();
        if self.at(SyntaxKind::L_PAREN) {
            self.builder.start_node(SyntaxKind::SUBQUERY_TABLE.into());
            self.bump(); // (
            self.parse_stmt();
            self.expect(SyntaxKind::R_PAREN, "')'");
            self.parse_optional_table_alias();
            self.builder.finish_node();
        } else if self.at(SyntaxKind::PARAM) {
            self.builder.start_node(SyntaxKind::PARAM_TABLE.into());
            self.bump(); // $param
            self.parse_optional_table_alias();
            self.builder.finish_node();
        } else if self.at_ident() && self.peek() == Some(SyntaxKind::L_PAREN) {
            self.builder.start_node(SyntaxKind::FN_CALL_TABLE.into());
            self.parse_call_expr();
            self.parse_optional_table_alias();
            self.builder.finish_node();
        } else if self.at_ident() {
            self.builder.start_node(SyntaxKind::TABLE_REF.into());
            self.bump(); // table or schema name
            if self.eat(SyntaxKind::DOT) {
                self.expect_ident("table name after '.'");
            }
            self.parse_optional_table_alias();
            self.builder.finish_node();
        } else {
            self.error("Expected table name, function call, or subquery");
        }
    }

    fn parse_optional_table_alias(&mut self) {
        if self.at(SyntaxKind::AS_KW) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::TABLE_ALIAS.into());
            self.bump(); // as
            self.expect_ident("table alias");
            if self.eat(SyntaxKind::L_PAREN) {
                loop {
                    self.expect_ident("column alias");
                    if !self.eat(SyntaxKind::COMMA) {
                        break;
                    }
                }
                self.expect(SyntaxKind::R_PAREN, "')'");
            }
            self.builder.finish_node();
        } else if self.at_alias_ident() {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::TABLE_ALIAS.into());
            self.bump();
            if self.eat(SyntaxKind::L_PAREN) {
                loop {
                    self.expect_ident("column alias");
                    if !self.eat(SyntaxKind::COMMA) {
                        break;
                    }
                }
                self.expect(SyntaxKind::R_PAREN, "')'");
            }
            self.builder.finish_node();
        }
    }

    fn at_alias_ident(&self) -> bool {
        if self.at_lock_clause_start() {
            return false;
        }
        match self.current() {
            Some(SyntaxKind::IDENT | SyntaxKind::QUOTED_IDENT) => true,
            _ => false,
        }
    }

    fn at_clause_boundary(&self) -> bool {
        if self.at_lock_clause_start() {
            return true;
        }
        matches!(
            self.current(),
            Some(
                | SyntaxKind::UNION_KW
                | SyntaxKind::INTERSECT_KW
                | SyntaxKind::EXCEPT_KW               | SyntaxKind::GROUP_KW
                    | SyntaxKind::HAVING_KW
                    | SyntaxKind::SELECT_KW
                    | SyntaxKind::ORDER_KW
                    | SyntaxKind::LIMIT_KW
                    | SyntaxKind::OFFSET_KW
                    | SyntaxKind::JOIN_KW
                    | SyntaxKind::INNER_KW
                    | SyntaxKind::LEFT_KW
                    | SyntaxKind::RIGHT_KW
                    | SyntaxKind::FULL_KW
                    | SyntaxKind::CROSS_KW
                    | SyntaxKind::ON_KW
                    | SyntaxKind::RETURNING_KW
                    | SyntaxKind::SET_KW
                    | SyntaxKind::USING_KW
            )
        )
    }

    fn parse_where_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::WHERE_CLAUSE.into());
        self.bump(); // where
        self.parse_expr();
        self.builder.finish_node();
    }

    fn parse_group_by_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::GROUP_BY_CLAUSE.into());
        self.bump(); // group
        self.expect(SyntaxKind::BY_KW, "'by'");
        loop {
            self.parse_expr();
            if !self.eat(SyntaxKind::COMMA) {
                break;
            }
        }
        self.builder.finish_node();
    }

    fn parse_having_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::HAVING_CLAUSE.into());
        self.bump(); // having
        self.parse_expr();
        self.builder.finish_node();
    }

    fn parse_order_by_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::ORDER_BY_CLAUSE.into());
        self.bump(); // order
        self.expect(SyntaxKind::BY_KW, "'by'");
        loop {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::ORDER_ITEM.into());
            self.parse_expr();
            if self.at(SyntaxKind::ASC_KW) || self.at(SyntaxKind::DESC_KW) {
                self.bump();
            }
            if self.eat(SyntaxKind::NULLS_KW) {
                if self.at(SyntaxKind::FIRST_KW) || self.at(SyntaxKind::LAST_KW) {
                    self.bump();
                }
            }
            self.builder.finish_node();
            if !self.eat(SyntaxKind::COMMA) {
                break;
            }
        }
        self.builder.finish_node();
    }

    fn parse_limit_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::LIMIT_CLAUSE.into());
        self.bump(); // limit
        self.parse_expr();
        self.builder.finish_node();
    }

    fn parse_offset_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::OFFSET_CLAUSE.into());
        self.bump(); // offset
        self.parse_expr();
        self.builder.finish_node();
    }

    fn parse_lock_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::LOCK_CLAUSE.into());
        self.bump(); // for
        if self.eat_word("no") {
            let _ = self.eat_word("key");
            let _ = self.eat(SyntaxKind::UPDATE_KW);
        } else if self.eat_word("key") {
            let _ = self.eat_word("share");
        } else if !self.eat(SyntaxKind::UPDATE_KW) {
            let _ = self.eat_word("share");
        }
        if self.eat_word("of") {
            let _ = self.eat_ident();
            while self.eat(SyntaxKind::COMMA) {
                let _ = self.eat_ident();
            }
        }
        if self.eat_word("nowait") {
            // FOR ... NOWAIT
        } else if self.eat_word("skip") {
            let _ = self.eat_word("locked");
        }
        self.builder.finish_node();
    }

    // =========================================================================
    // DML statements (UPDATE / DELETE / INSERT)
    // =========================================================================

    fn parse_update_stmt_with_checkpoint(&mut self, checkpoint: Checkpoint) {
        self.skip_trivia();
        self.builder
            .start_node_at(checkpoint, SyntaxKind::UPDATE_STMT.into());
        self.bump(); // update
        self.parse_table_factor();

        if self.expect(SyntaxKind::SET_KW, "'set'") {
            loop {
                self.skip_trivia();
                self.builder.start_node(SyntaxKind::SET_ITEM.into());
                self.expect_ident("column name");
                self.expect(SyntaxKind::EQ, "'='");
                self.parse_expr();
                self.builder.finish_node();
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
        }

        if self.at(SyntaxKind::FROM_KW) {
            self.parse_from_clause();
            self.parse_joins();
        }
        if self.at(SyntaxKind::WHERE_KW) {
            self.parse_where_clause();
        }
        if self.at(SyntaxKind::RETURNING_KW) {
            self.parse_returning_clause();
        }

        self.builder.finish_node();
    }

    fn parse_delete_stmt_with_checkpoint(&mut self, checkpoint: Checkpoint) {
        self.skip_trivia();
        self.builder
            .start_node_at(checkpoint, SyntaxKind::DELETE_STMT.into());
        self.bump(); // delete
        self.expect(SyntaxKind::FROM_KW, "'from'");
        self.parse_table_factor();

        if self.eat(SyntaxKind::USING_KW) {
            self.parse_table_factor();
            while self.eat(SyntaxKind::COMMA) {
                self.parse_table_factor();
            }
        }
        if self.at(SyntaxKind::WHERE_KW) {
            self.parse_where_clause();
        }
        if self.at(SyntaxKind::RETURNING_KW) {
            self.parse_returning_clause();
        }

        self.builder.finish_node();
    }

    fn parse_insert_target_table(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::TABLE_REF.into());
        self.expect_ident("table name");
        if self.eat(SyntaxKind::DOT) {
            self.expect_ident("table name");
        }
        if self.at(SyntaxKind::AS_KW) {
            self.parse_optional_table_alias();
        }
        self.builder.finish_node();
    }

    fn parse_insert_stmt_with_checkpoint(&mut self, checkpoint: Checkpoint) {
        self.skip_trivia();
        self.builder
            .start_node_at(checkpoint, SyntaxKind::INSERT_STMT.into());
        self.bump(); // insert
        self.expect(SyntaxKind::INTO_KW, "'into'");
        self.parse_insert_target_table();

        // Optional column list
        if self.at(SyntaxKind::L_PAREN) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::INSERT_COLUMNS.into());
            self.bump(); // (
            loop {
                self.expect_ident("column name");
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
            self.expect(SyntaxKind::R_PAREN, "')'");
            self.builder.finish_node();
        }

        if self.at(SyntaxKind::VALUES_KW) {
            self.bump();
            loop {
                if self.at(SyntaxKind::L_PAREN) {
                    self.skip_trivia();
                    self.builder.start_node(SyntaxKind::VALUES_ROW.into());
                    self.bump(); // (
                    loop {
                        self.parse_expr();
                        if !self.eat(SyntaxKind::COMMA) {
                            break;
                        }
                    }
                    self.expect(SyntaxKind::R_PAREN, "')'");
                    self.builder.finish_node();
                } else {
                    self.error("Expected '(' for VALUES row");
                    break;
                }
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
        } else if matches!(
            self.current(),
            Some(SyntaxKind::SELECT_KW | SyntaxKind::FROM_KW | SyntaxKind::WITH_KW)
        ) {
            self.parse_stmt();
        } else {
            self.error("Expected VALUES or SELECT in INSERT statement");
        }

        if self.at(SyntaxKind::ON_KW)
            && self
                .peek_nth_non_trivia(1)
                .is_some_and(|t| t.text.eq_ignore_ascii_case("conflict"))
        {
            self.parse_on_conflict_clause();
        }

        if self.at(SyntaxKind::RETURNING_KW) {
            self.parse_returning_clause();
        }

        self.builder.finish_node();
    }

    fn parse_on_conflict_clause(&mut self) {
        self.skip_trivia();
        self.builder
            .start_node(SyntaxKind::ON_CONFLICT_CLAUSE.into());
        self.bump(); // on
        let _ = self.eat_word("conflict");

        // Optional conflict target: `(col1, col2) [WHERE pred]` or `ON CONSTRAINT name`
        if self.at(SyntaxKind::L_PAREN) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::CONFLICT_TARGET.into());
            self.bump(); // (
            loop {
                self.expect_ident("conflict column name");
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
            self.expect(SyntaxKind::R_PAREN, "')'");
            if self.at(SyntaxKind::WHERE_KW) {
                self.parse_where_clause();
            }
            self.builder.finish_node();
        } else if self.at(SyntaxKind::ON_KW) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::CONFLICT_TARGET.into());
            self.bump(); // on
            self.expect(SyntaxKind::CONSTRAINT_KW, "'constraint'");
            self.expect_ident("constraint name");
            self.builder.finish_node();
        }

        if !self.eat_word("do") {
            self.error("Expected 'do' in ON CONFLICT clause");
            self.builder.finish_node();
            return;
        }

        if self.eat_word("nothing") {
            // DO NOTHING
        } else if self.at(SyntaxKind::UPDATE_KW) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::DO_UPDATE_CLAUSE.into());
            self.bump(); // update
            if self.expect(SyntaxKind::SET_KW, "'set'") {
                loop {
                    self.skip_trivia();
                    self.builder.start_node(SyntaxKind::SET_ITEM.into());
                    self.expect_ident("column name");
                    self.expect(SyntaxKind::EQ, "'='");
                    self.parse_expr();
                    self.builder.finish_node();
                    if !self.eat(SyntaxKind::COMMA) {
                        break;
                    }
                }
            }
            if self.at(SyntaxKind::WHERE_KW) {
                self.parse_where_clause();
            }
            self.builder.finish_node();
        } else {
            self.error("Expected 'nothing' or 'update' after 'do' in ON CONFLICT");
        }

        self.builder.finish_node();
    }

    fn parse_returning_clause(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::RETURNING_CLAUSE.into());
        self.bump(); // returning
        loop {
            self.parse_select_item();
            if !self.eat(SyntaxKind::COMMA) {
                break;
            }
        }
        self.builder.finish_node();
    }

    // =========================================================================
    // Expressions (precedence climbing)
    // =========================================================================

    fn parse_expr(&mut self) {
        self.parse_or_expr();
    }

    fn parse_or_expr(&mut self) {
        let cp = self.builder.checkpoint();
        self.parse_and_expr();
        while self.at(SyntaxKind::OR_KW) {
            self.builder
                .start_node_at(cp, SyntaxKind::BINARY_EXPR.into());
            self.bump();
            self.parse_and_expr();
            self.builder.finish_node();
        }
    }

    fn parse_and_expr(&mut self) {
        let cp = self.builder.checkpoint();
        self.parse_not_expr();
        while self.at(SyntaxKind::AND_KW) {
            self.builder
                .start_node_at(cp, SyntaxKind::BINARY_EXPR.into());
            self.bump();
            self.parse_not_expr();
            self.builder.finish_node();
        }
    }

    fn parse_not_expr(&mut self) {
        if self.at(SyntaxKind::NOT_KW) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::UNARY_EXPR.into());
            self.bump();
            self.parse_not_expr();
            self.builder.finish_node();
        } else {
            self.parse_comparison_expr();
        }
    }

    fn parse_comparison_expr(&mut self) {
        let cp = self.builder.checkpoint();
        self.parse_additive_expr();

        loop {
            match self.current() {
                Some(
                    SyntaxKind::EQ
                    | SyntaxKind::NEQ
                    | SyntaxKind::LT
                    | SyntaxKind::LTE
                    | SyntaxKind::GT
                    | SyntaxKind::GTE
                    | SyntaxKind::LIKE_KW
                    | SyntaxKind::ILIKE_KW,
                ) => {
                    self.builder
                        .start_node_at(cp, SyntaxKind::BINARY_EXPR.into());
                    self.bump();
                    self.parse_additive_expr();
                    self.builder.finish_node();
                }
                Some(SyntaxKind::IS_KW) => {
                    self.builder
                        .start_node_at(cp, SyntaxKind::IS_NULL_EXPR.into());
                    self.bump(); // is
                    self.eat(SyntaxKind::NOT_KW);
                    if !self.eat(SyntaxKind::NULL_KW)
                        && !self.eat(SyntaxKind::TRUE_KW)
                        && !self.eat(SyntaxKind::FALSE_KW)
                    {
                        self.error("Expected NULL, TRUE, or FALSE after IS");
                    }
                    self.builder.finish_node();
                }
                Some(SyntaxKind::IN_KW) => {
                    self.builder.start_node_at(cp, SyntaxKind::IN_EXPR.into());
                    self.bump(); // in
                    if self.expect(SyntaxKind::L_PAREN, "'('") {
                        loop {
                            self.parse_expr();
                            if !self.eat(SyntaxKind::COMMA) {
                                break;
                            }
                        }
                        self.expect(SyntaxKind::R_PAREN, "')'");
                    }
                    self.builder.finish_node();
                }
                Some(SyntaxKind::BETWEEN_KW) => {
                    self.builder
                        .start_node_at(cp, SyntaxKind::BETWEEN_EXPR.into());
                    self.bump(); // between
                    self.parse_additive_expr();
                    self.expect(SyntaxKind::AND_KW, "'and'");
                    self.parse_additive_expr();
                    self.builder.finish_node();
                }
                Some(SyntaxKind::NOT_KW)
                    if matches!(
                        self.peek(),
                        Some(
                            SyntaxKind::IN_KW
                                | SyntaxKind::LIKE_KW
                                | SyntaxKind::ILIKE_KW
                                | SyntaxKind::BETWEEN_KW
                        )
                    ) =>
                {
                    if self.peek() == Some(SyntaxKind::BETWEEN_KW) {
                        self.builder
                            .start_node_at(cp, SyntaxKind::BETWEEN_EXPR.into());
                        self.bump(); // not
                        self.bump(); // between
                        self.parse_additive_expr();
                        self.expect(SyntaxKind::AND_KW, "'and'");
                        self.parse_additive_expr();
                        self.builder.finish_node();
                    } else if self.peek() == Some(SyntaxKind::IN_KW) {
                        self.builder.start_node_at(cp, SyntaxKind::IN_EXPR.into());
                        self.bump(); // not
                        self.bump(); // in
                        if self.expect(SyntaxKind::L_PAREN, "'('") {
                            loop {
                                self.parse_expr();
                                if !self.eat(SyntaxKind::COMMA) {
                                    break;
                                }
                            }
                            self.expect(SyntaxKind::R_PAREN, "')'");
                        }
                        self.builder.finish_node();
                    } else {
                        self.builder
                            .start_node_at(cp, SyntaxKind::BINARY_EXPR.into());
                        self.bump(); // not
                        self.bump(); // like / ilike
                        self.parse_additive_expr();
                        self.builder.finish_node();
                    }
                }
                _ => break,
            }
        }
    }

    fn parse_additive_expr(&mut self) {
        let cp = self.builder.checkpoint();
        self.parse_multiplicative_expr();
        while matches!(
            self.current(),
            Some(SyntaxKind::PLUS | SyntaxKind::MINUS | SyntaxKind::DPIPE)
        ) {
            self.builder
                .start_node_at(cp, SyntaxKind::BINARY_EXPR.into());
            self.bump();
            self.parse_multiplicative_expr();
            self.builder.finish_node();
        }
    }

    fn parse_multiplicative_expr(&mut self) {
        let cp = self.builder.checkpoint();
        self.parse_unary_expr();
        while matches!(
            self.current(),
            Some(SyntaxKind::STAR | SyntaxKind::SLASH | SyntaxKind::PERCENT)
        ) {
            self.builder
                .start_node_at(cp, SyntaxKind::BINARY_EXPR.into());
            self.bump();
            self.parse_unary_expr();
            self.builder.finish_node();
        }
    }

    fn parse_unary_expr(&mut self) {
        if matches!(self.current(), Some(SyntaxKind::MINUS | SyntaxKind::PLUS)) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::UNARY_EXPR.into());
            self.bump();
            self.parse_unary_expr();
            self.builder.finish_node();
        } else {
            self.parse_postfix_expr();
        }
    }

    fn parse_postfix_expr(&mut self) {
        let cp = self.builder.checkpoint();
        self.parse_primary_expr();
        loop {
            if self.at(SyntaxKind::COLON_COLON) {
                self.builder.start_node_at(cp, SyntaxKind::CAST_EXPR.into());
                self.bump(); // ::
                self.parse_type_ref();
                self.builder.finish_node();
            } else if self.at(SyntaxKind::FILTER_KW) {
                self.builder
                    .start_node_at(cp, SyntaxKind::FILTER_EXPR.into());
                self.bump(); // filter
                if self.expect(SyntaxKind::L_PAREN, "'('") {
                    if self.expect(SyntaxKind::WHERE_KW, "'where'") {
                        self.parse_expr();
                    }
                    self.expect(SyntaxKind::R_PAREN, "')'");
                }
                self.builder.finish_node();
            } else if self.at(SyntaxKind::OVER_KW) {
                self.builder.start_node_at(cp, SyntaxKind::OVER_EXPR.into());
                self.bump(); // over
                if self.expect(SyntaxKind::L_PAREN, "'('") {
                    if self.at(SyntaxKind::PARTITION_KW) {
                        self.skip_trivia();
                        self.builder
                            .start_node(SyntaxKind::PARTITION_BY_CLAUSE.into());
                        self.bump(); // partition
                        self.expect(SyntaxKind::BY_KW, "'by'");
                        loop {
                            self.parse_expr();
                            if !self.eat(SyntaxKind::COMMA) {
                                break;
                            }
                        }
                        self.builder.finish_node();
                    }
                    if self.at(SyntaxKind::ORDER_KW) {
                        self.parse_order_by_clause();
                    }
                    if matches!(
                        self.current(),
                        Some(SyntaxKind::ROWS_KW | SyntaxKind::RANGE_KW | SyntaxKind::GROUPS_KW)
                    ) {
                        self.skip_trivia();
                        self.builder.start_node(SyntaxKind::WINDOW_FRAME.into());
                        while !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
                            self.bump();
                        }
                        self.builder.finish_node();
                    }
                    self.expect(SyntaxKind::R_PAREN, "')'");
                }
                self.builder.finish_node();
            } else {
                break;
            }
        }
    }

    fn parse_primary_expr(&mut self) {
        self.skip_trivia();
        match self.current() {
            Some(SyntaxKind::NUMBER | SyntaxKind::STRING | SyntaxKind::TRUE_KW | SyntaxKind::FALSE_KW | SyntaxKind::NULL_KW) => {
                self.builder.start_node(SyntaxKind::LITERAL_EXPR.into());
                self.bump();
                self.builder.finish_node();
            }
            Some(SyntaxKind::PARAM) => {
                self.builder.start_node(SyntaxKind::PARAM_EXPR.into());
                self.bump();
                self.builder.finish_node();
            }
            Some(SyntaxKind::INTERVAL_KW) if self.peek() == Some(SyntaxKind::STRING) => {
                self.builder.start_node(SyntaxKind::INTERVAL_EXPR.into());
                self.bump(); // interval
                self.expect(SyntaxKind::STRING, "interval string literal");
                self.builder.finish_node();
            }
            Some(SyntaxKind::CAST_KW) => {
                self.builder.start_node(SyntaxKind::CAST_EXPR.into());
                self.bump(); // cast
                if self.expect(SyntaxKind::L_PAREN, "'('") {
                    self.parse_expr();
                    self.expect(SyntaxKind::AS_KW, "'as'");
                    self.parse_type_ref();
                    self.expect(SyntaxKind::R_PAREN, "')'");
                }
                self.builder.finish_node();
            }
            Some(SyntaxKind::CASE_KW) => {
                self.parse_case_expr();
            }
            Some(SyntaxKind::EXISTS_KW) => {
                self.builder.start_node(SyntaxKind::EXISTS_EXPR.into());
                self.bump(); // exists
                if self.expect(SyntaxKind::L_PAREN, "'('") {
                    self.parse_stmt();
                    self.expect(SyntaxKind::R_PAREN, "')'");
                }
                self.builder.finish_node();
            }
            Some(SyntaxKind::EXTRACT_KW) if self.peek() == Some(SyntaxKind::L_PAREN) => {
                self.builder.start_node(SyntaxKind::EXTRACT_EXPR.into());
                self.bump(); // extract
                if self.expect(SyntaxKind::L_PAREN, "'('") {
                    self.expect_ident("date/time field");
                    self.expect(SyntaxKind::FROM_KW, "'from'");
                    self.parse_expr();
                    self.expect(SyntaxKind::R_PAREN, "')'");
                }
                self.builder.finish_node();
            }
            Some(SyntaxKind::L_PAREN) => {
                if matches!(
                    self.peek(),
                    Some(SyntaxKind::SELECT_KW | SyntaxKind::FROM_KW | SyntaxKind::WITH_KW)
                ) {
                    self.builder.start_node(SyntaxKind::SUBQUERY_EXPR.into());
                    self.bump(); // (
                    self.parse_stmt();
                    self.expect(SyntaxKind::R_PAREN, "')'");
                    self.builder.finish_node();
                } else {
                    self.builder.start_node(SyntaxKind::PAREN_EXPR.into());
                    self.bump(); // (
                    self.parse_expr();
                    self.expect(SyntaxKind::R_PAREN, "')'");
                    self.builder.finish_node();
                }
            }
            Some(SyntaxKind::STAR) => {
                self.builder.start_node(SyntaxKind::STAR_EXPR.into());
                self.bump();
                self.builder.finish_node();
            }
            Some(SyntaxKind::LEFT_KW | SyntaxKind::RIGHT_KW)
                if self.peek() == Some(SyntaxKind::L_PAREN) =>
            {
                self.parse_call_expr();
            }
            _ if self.at_ident() => {
                // Typed literal like `date '2026-11-01'` or `timestamptz '...'`
                if self.peek() == Some(SyntaxKind::STRING)
                    && self
                        .current_text()
                        .is_some_and(|t| {
                            matches!(
                                t.to_ascii_lowercase().as_str(),
                                "date" | "time" | "timestamp" | "timestamptz" | "uuid" | "json" | "jsonb"
                            )
                        })
                {
                    self.builder
                        .start_node(SyntaxKind::TYPED_LITERAL_EXPR.into());
                    self.bump(); // type keyword
                    self.bump(); // string
                    self.builder.finish_node();
                } else if self.peek() == Some(SyntaxKind::L_PAREN) {
                    self.parse_call_expr();
                } else {
                    // Column reference: ident, table.ident, table.*, schema.table.ident, or schema.table.*
                    let cp = self.builder.checkpoint();
                    self.bump(); // first ident
                    if self.eat(SyntaxKind::DOT) {
                        if self.eat(SyntaxKind::STAR) {
                            self.builder
                                .start_node_at(cp, SyntaxKind::QUALIFIED_STAR_EXPR.into());
                            self.builder.finish_node();
                        } else {
                            self.expect_ident("column or table name after '.'");
                            if self.eat(SyntaxKind::DOT) {
                                if self.eat(SyntaxKind::STAR) {
                                    self.builder
                                        .start_node_at(cp, SyntaxKind::QUALIFIED_STAR_EXPR.into());
                                    self.builder.finish_node();
                                } else {
                                    self.builder
                                        .start_node_at(cp, SyntaxKind::COLUMN_REF.into());
                                    self.expect_ident("column name after '.'");
                                    self.builder.finish_node();
                                }
                            } else {
                                self.builder
                                    .start_node_at(cp, SyntaxKind::COLUMN_REF.into());
                                self.builder.finish_node();
                            }
                        }
                    } else {
                        self.builder
                            .start_node_at(cp, SyntaxKind::COLUMN_REF.into());
                        self.builder.finish_node();
                    }
                }
            }
            _ => {
                self.error("Expected expression");
            }
        }
    }

    fn parse_call_expr(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::CALL_EXPR.into());
        self.bump(); // fn name
        if self.expect(SyntaxKind::L_PAREN, "'('") {
            if !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
                self.eat(SyntaxKind::DISTINCT_KW);
                loop {
                    self.parse_expr();
                    if !self.eat(SyntaxKind::COMMA) {
                        break;
                    }
                }
                if self.at(SyntaxKind::ORDER_KW) {
                    self.parse_order_by_clause();
                }
            }
            self.expect(SyntaxKind::R_PAREN, "')'");
        }
        self.builder.finish_node();
    }

    fn parse_case_expr(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::CASE_EXPR.into());
        self.bump(); // case
        if !self.at(SyntaxKind::WHEN_KW) && !self.at(SyntaxKind::END_KW) && !self.at_eof() {
            self.parse_expr();
        }
        while self.at(SyntaxKind::WHEN_KW) {
            self.skip_trivia();
            self.builder.start_node(SyntaxKind::WHEN_CLAUSE.into());
            self.bump(); // when
            self.parse_expr();
            self.expect(SyntaxKind::THEN_KW, "'then'");
            self.parse_expr();
            self.builder.finish_node();
        }
        if self.eat(SyntaxKind::ELSE_KW) {
            self.parse_expr();
        }
        self.expect(SyntaxKind::END_KW, "'end'");
        self.builder.finish_node();
    }

    // =========================================================================
    // schema.sql DDL parser
    // =========================================================================

    fn parse_schema_file(&mut self) {
        self.builder.start_node(SyntaxKind::SCHEMA_FILE.into());
        while !self.at_eof() {
            if self.at(SyntaxKind::CREATE_KW) {
                self.skip_trivia();
                let next_text = {
                    let mut j = self.pos + 1;
                    while j < self.tokens.len() && self.tokens[j].kind.is_trivia() {
                        j += 1;
                    }
                    self.tokens.get(j).map(|t| t.text)
                };
                if self.peek() == Some(SyntaxKind::DOMAIN_KW) {
                    self.parse_create_domain_stmt();
                } else if self.peek() == Some(SyntaxKind::TABLE_KW) {
                    self.parse_create_table_stmt();
                } else if self.peek() == Some(SyntaxKind::UNIQUE_KW)
                    || next_text.is_some_and(|t| {
                        t.eq_ignore_ascii_case("index")
                            || t.eq_ignore_ascii_case("extension")
                            || t.eq_ignore_ascii_case("schema")
                    })
                {
                    // Ignore auxiliary DDL statements like CREATE [UNIQUE] INDEX, CREATE EXTENSION, CREATE SCHEMA.
                    while !self.at(SyntaxKind::SEMI) && !self.at_eof() {
                        self.bump();
                    }
                    self.eat(SyntaxKind::SEMI);
                } else {
                    self.parse_create_table_stmt();
                }
            } else if self.at(SyntaxKind::SEMI) {
                self.bump();
            } else {
                self.bump_error("Expected CREATE TABLE or CREATE DOMAIN statement");
            }
        }
        self.skip_trivia();
        self.builder.finish_node();
    }

    fn parse_create_domain_stmt(&mut self) {
        self.skip_trivia();
        self.builder
            .start_node(SyntaxKind::CREATE_DOMAIN_STMT.into());
        self.bump(); // create
        self.expect(SyntaxKind::DOMAIN_KW, "'domain'");
        self.expect_ident("domain name");
        if self.eat(SyntaxKind::DOT) {
            self.expect_ident("domain name after '.'");
        }
        self.eat(SyntaxKind::AS_KW);
        self.parse_type_ref();
        // Skip optional domain constraints (`NOT NULL`, `DEFAULT ...`, `CHECK (...)`) until `;`
        while !self.at(SyntaxKind::SEMI) && !self.at_eof() {
            self.bump();
        }
        self.eat(SyntaxKind::SEMI);
        self.builder.finish_node();
    }

    fn parse_create_table_stmt(&mut self) {
        self.skip_trivia();
        self.builder
            .start_node(SyntaxKind::CREATE_TABLE_STMT.into());
        self.bump(); // create
        self.expect(SyntaxKind::TABLE_KW, "'table'");
        // Optional `IF NOT EXISTS`
        if self
            .current_text()
            .is_some_and(|t| t.eq_ignore_ascii_case("if"))
        {
            self.bump(); // if
            if self.at(SyntaxKind::NOT_KW) {
                self.bump(); // not
            }
            if self.at(SyntaxKind::EXISTS_KW) {
                self.bump(); // exists
            }
        }
        self.expect_ident("table name");
        if self.eat(SyntaxKind::DOT) {
            self.expect_ident("table name after '.'");
        }
        if self.expect(SyntaxKind::L_PAREN, "'('") {
            while !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
                if matches!(
                    self.current(),
                    Some(
                        SyntaxKind::PRIMARY_KW
                            | SyntaxKind::CONSTRAINT_KW
                            | SyntaxKind::FOREIGN_KW
                            | SyntaxKind::UNIQUE_KW
                            | SyntaxKind::CHECK_KW
                    )
                ) {
                    self.parse_table_constraint();
                } else {
                    self.parse_column_def();
                }
                if !self.eat(SyntaxKind::COMMA) {
                    break;
                }
            }
            self.expect(SyntaxKind::R_PAREN, "')'");
        }
        self.eat(SyntaxKind::SEMI);
        self.builder.finish_node();
    }

    fn parse_column_def(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::COLUMN_DEF.into());
        self.expect_ident("column name");
        self.parse_type_ref();

        // Column constraints: PRIMARY KEY, NOT NULL, NULL, UNIQUE, REFERENCES table[(col)], DEFAULT expr, CHECK (...)
        while !self.at(SyntaxKind::COMMA) && !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
            match self.current() {
                Some(SyntaxKind::PRIMARY_KW) => {
                    self.bump();
                    self.expect(SyntaxKind::KEY_KW, "'key'");
                }
                Some(SyntaxKind::NOT_KW) => {
                    self.bump();
                    self.expect(SyntaxKind::NULL_KW, "'null'");
                }
                Some(SyntaxKind::NULL_KW | SyntaxKind::UNIQUE_KW) => {
                    self.bump();
                }
                Some(SyntaxKind::REFERENCES_KW) => {
                    self.bump();
                    self.expect_ident("referenced table");
                    if self.eat(SyntaxKind::DOT) {
                        self.expect_ident("referenced table name after '.'");
                    }
                    if self.eat(SyntaxKind::L_PAREN) {
                        while !self.at(SyntaxKind::R_PAREN) && !self.at_eof() {
                            self.bump();
                        }
                        self.expect(SyntaxKind::R_PAREN, "')'");
                    }
                }
                Some(SyntaxKind::DEFAULT_KW) => {
                    self.bump();
                    self.parse_expr();
                }
                Some(SyntaxKind::CHECK_KW) => {
                    self.bump();
                    if self.eat(SyntaxKind::L_PAREN) {
                        let mut depth = 1usize;
                        while depth > 0 && !self.at_eof() {
                            if self.at(SyntaxKind::L_PAREN) {
                                depth += 1;
                            } else if self.at(SyntaxKind::R_PAREN) {
                                depth -= 1;
                            }
                            self.bump();
                        }
                    }
                }
                _ => {
                    self.bump();
                }
            }
        }
        self.builder.finish_node();
    }

    fn parse_table_constraint(&mut self) {
        self.skip_trivia();
        self.builder.start_node(SyntaxKind::TABLE_CONSTRAINT.into());
        let mut depth = 0usize;
        while !self.at_eof() {
            if depth == 0 && (self.at(SyntaxKind::COMMA) || self.at(SyntaxKind::R_PAREN)) {
                break;
            }
            if self.at(SyntaxKind::L_PAREN) {
                depth += 1;
            } else if self.at(SyntaxKind::R_PAREN) {
                depth = depth.saturating_sub(1);
            }
            self.bump();
        }
        self.builder.finish_node();
    }
}
