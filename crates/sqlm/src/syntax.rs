use rowan::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
#[allow(non_camel_case_types)]
pub enum SyntaxKind {
    // Trivia & errors
    WHITESPACE = 0,
    COMMENT,
    ERROR,

    // Literals & identifiers
    IDENT,
    PARAM,  // $name
    NUMBER,
    STRING, // '...'
    QUOTED_IDENT,

    // Punctuation & operators
    L_PAREN,
    R_PAREN,
    L_BRACKET,
    R_BRACKET,
    L_BRACE,
    R_BRACE,
    COMMA,
    SEMI,
    DOT,
    DOT_DOT,     // ..
    DOT_DOT_DOT, // ...
    STAR,
    QUESTION,
    BANG,        // !
    COLON,       // :
    COLON_COLON, // ::
    EQ,
    NEQ,         // <> or !=
    LT,
    LTE,
    GT,
    GTE,
    PLUS,
    MINUS,
    SLASH,
    PERCENT,
    DPIPE,       // ||

    // Module keywords
    IMPORT_KW,
    EXPORT_KW,
    EXTERN_KW,
    STRICT_KW,
    IMMUTABLE_KW,
    STABLE_KW,
    VOLATILE_KW,
    AGG_KW,
    WINDOW_KW,
    RETURNS_KW,
    TYPE_KW,
    REQUIRES_KW,
    DOMAIN_KW,
    FN_KW,
    EXPR_KW,
    QUERY_KW,
    MUT_KW,

    // SQL keywords
    SELECT_KW,
    FROM_KW,
    WHERE_KW,
    GROUP_KW,
    BY_KW,
    HAVING_KW,
    ORDER_KW,
    LIMIT_KW,
    OFFSET_KW,
    WITH_KW,
    RECURSIVE_KW,
    AS_KW,
    MATERIALIZED_KW,
    NOT_KW,
    DISTINCT_KW,
    ALL_KW,
    JOIN_KW,
    INNER_KW,
    LEFT_KW,
    RIGHT_KW,
    FULL_KW,
    OUTER_KW,
    CROSS_KW,
    ON_KW,
    AND_KW,
    OR_KW,
    IS_KW,
    NULL_KW,
    TRUE_KW,
    FALSE_KW,
    IN_KW,
    LIKE_KW,
    ILIKE_KW,
    CASE_KW,
    WHEN_KW,
    THEN_KW,
    ELSE_KW,
    END_KW,
    CAST_KW,
    FILTER_KW,
    INTERVAL_KW,
    OVER_KW,
    PARTITION_KW,
    ROWS_KW,
    RANGE_KW,
    GROUPS_KW,
    BETWEEN_KW,
    UNBOUNDED_KW,
    PRECEDING_KW,
    FOLLOWING_KW,
    CURRENT_KW,
    ROW_KW,
    EXISTS_KW,
    EXTRACT_KW,
    UNION_KW,
    INTERSECT_KW,
    EXCEPT_KW,
    ASC_KW,
    DESC_KW,
    NULLS_KW,
    FIRST_KW,
    LAST_KW,
    UPDATE_KW,
    SET_KW,
    DELETE_KW,
    USING_KW,
    INSERT_KW,
    INTO_KW,
    VALUES_KW,
    RETURNING_KW,
    CREATE_KW,
    TABLE_KW,
    PRIMARY_KW,
    KEY_KW,
    REFERENCES_KW,
    UNIQUE_KW,
    DEFAULT_KW,
    CHECK_KW,
    CONSTRAINT_KW,
    FOREIGN_KW,

    // Composite CST nodes
    SOURCE_FILE,
    IMPORT_STMT,
    IMPORT_ITEM,
    DEF_ITEM,
    EXTERN_ITEM,
    EXTERN_TYPE_ITEM,
    REQUIRES_TABLE_ITEM,
    TYPE_PARAM_LIST,
    TYPE_PARAM,
    EXTERN_RETURN,
    PARAM_LIST,
    PARAM_DEF,
    TYPE_REF,
    TABLE_TYPE_REF,
    TABLE_TYPE_COL,

    // SQL statement nodes
    WITH_CLAUSE,
    CTE,
    SELECT_STMT,
    SET_OP_STMT,
    SELECT_CLAUSE,
    DISTINCT_ON_CLAUSE,
    SELECT_ITEM,
    FROM_CLAUSE,
    JOIN_CLAUSE,
    WHERE_CLAUSE,
    GROUP_BY_CLAUSE,
    HAVING_CLAUSE,
    ORDER_BY_CLAUSE,
    ORDER_ITEM,
    LIMIT_CLAUSE,
    OFFSET_CLAUSE,
    LOCK_CLAUSE,
    UPDATE_STMT,
    SET_ITEM,
    DELETE_STMT,
    INSERT_STMT,
    INSERT_COLUMNS,
    VALUES_ROW,
    ON_CONFLICT_CLAUSE,
    CONFLICT_TARGET,
    DO_UPDATE_CLAUSE,
    RETURNING_CLAUSE,

    // Table / source nodes
    TABLE_REF,
    FN_CALL_TABLE,
    SUBQUERY_TABLE,
    PARAM_TABLE,
    TABLE_ALIAS,

    // Expression nodes
    COLUMN_REF,
    LITERAL_EXPR,
    PARAM_EXPR,
    PAREN_EXPR,
    UNARY_EXPR,
    BINARY_EXPR,
    IS_NULL_EXPR,
    IN_EXPR,
    BETWEEN_EXPR,
    EXISTS_EXPR,
    EXTRACT_EXPR,
    CAST_EXPR,
    CALL_EXPR,
    FILTER_EXPR,
    OVER_EXPR,
    PARTITION_BY_CLAUSE,
    WINDOW_FRAME,
    CASE_EXPR,
    WHEN_CLAUSE,
    INTERVAL_EXPR,
    TYPED_LITERAL_EXPR,
    SUBQUERY_EXPR,
    STAR_EXPR,
    QUALIFIED_STAR_EXPR,

    // Schema DDL nodes
    SCHEMA_FILE,
    CREATE_TABLE_STMT,
    CREATE_DOMAIN_STMT,
    COLUMN_DEF,
    TABLE_CONSTRAINT,

    // Sentinel (must be last)
    __LAST,
}

impl SyntaxKind {
    pub fn is_trivia(self) -> bool {
        matches!(self, SyntaxKind::WHITESPACE | SyntaxKind::COMMENT)
    }

    pub fn from_keyword(text: &str) -> Option<SyntaxKind> {
        let upper = text.to_ascii_uppercase();
        Some(match upper.as_str() {
            "IMPORT" => SyntaxKind::IMPORT_KW,
            "EXPORT" => SyntaxKind::EXPORT_KW,
            "EXTERN" => SyntaxKind::EXTERN_KW,
            "STRICT" => SyntaxKind::STRICT_KW,
            "IMMUTABLE" => SyntaxKind::IMMUTABLE_KW,
            "STABLE" => SyntaxKind::STABLE_KW,
            "VOLATILE" => SyntaxKind::VOLATILE_KW,
            "AGG" => SyntaxKind::AGG_KW,
            "WINDOW" => SyntaxKind::WINDOW_KW,
            "RETURNS" => SyntaxKind::RETURNS_KW,
            "TYPE" => SyntaxKind::TYPE_KW,
            "REQUIRES" => SyntaxKind::REQUIRES_KW,
            "DOMAIN" => SyntaxKind::DOMAIN_KW,
            "EXPR" => SyntaxKind::EXPR_KW,
            "FN" => SyntaxKind::FN_KW,
            "QUERY" => SyntaxKind::QUERY_KW,
            "MUT" => SyntaxKind::MUT_KW,
            "SELECT" => SyntaxKind::SELECT_KW,
            "FROM" => SyntaxKind::FROM_KW,
            "WHERE" => SyntaxKind::WHERE_KW,
            "GROUP" => SyntaxKind::GROUP_KW,
            "BY" => SyntaxKind::BY_KW,
            "HAVING" => SyntaxKind::HAVING_KW,
            "ORDER" => SyntaxKind::ORDER_KW,
            "LIMIT" => SyntaxKind::LIMIT_KW,
            "OFFSET" => SyntaxKind::OFFSET_KW,
            "WITH" => SyntaxKind::WITH_KW,
            "RECURSIVE" => SyntaxKind::RECURSIVE_KW,
            "AS" => SyntaxKind::AS_KW,
            "MATERIALIZED" => SyntaxKind::MATERIALIZED_KW,
            "NOT" => SyntaxKind::NOT_KW,
            "DISTINCT" => SyntaxKind::DISTINCT_KW,
            "ALL" => SyntaxKind::ALL_KW,
            "JOIN" => SyntaxKind::JOIN_KW,
            "INNER" => SyntaxKind::INNER_KW,
            "LEFT" => SyntaxKind::LEFT_KW,
            "RIGHT" => SyntaxKind::RIGHT_KW,
            "FULL" => SyntaxKind::FULL_KW,
            "OUTER" => SyntaxKind::OUTER_KW,
            "CROSS" => SyntaxKind::CROSS_KW,
            "ON" => SyntaxKind::ON_KW,
            "AND" => SyntaxKind::AND_KW,
            "OR" => SyntaxKind::OR_KW,
            "IS" => SyntaxKind::IS_KW,
            "NULL" => SyntaxKind::NULL_KW,
            "TRUE" => SyntaxKind::TRUE_KW,
            "FALSE" => SyntaxKind::FALSE_KW,
            "IN" => SyntaxKind::IN_KW,
            "LIKE" => SyntaxKind::LIKE_KW,
            "ILIKE" => SyntaxKind::ILIKE_KW,
            "OVER" => SyntaxKind::OVER_KW,
            "PARTITION" => SyntaxKind::PARTITION_KW,
            "ROWS" => SyntaxKind::ROWS_KW,
            "RANGE" => SyntaxKind::RANGE_KW,
            "GROUPS" => SyntaxKind::GROUPS_KW,
            "BETWEEN" => SyntaxKind::BETWEEN_KW,
            "UNBOUNDED" => SyntaxKind::UNBOUNDED_KW,
            "PRECEDING" => SyntaxKind::PRECEDING_KW,
            "FOLLOWING" => SyntaxKind::FOLLOWING_KW,
            "CURRENT" => SyntaxKind::CURRENT_KW,
            "ROW" => SyntaxKind::ROW_KW,
            "EXISTS" => SyntaxKind::EXISTS_KW,
            "EXTRACT" => SyntaxKind::EXTRACT_KW,
            "UNION" => SyntaxKind::UNION_KW,
            "INTERSECT" => SyntaxKind::INTERSECT_KW,
            "EXCEPT" => SyntaxKind::EXCEPT_KW,
            "CASE" => SyntaxKind::CASE_KW,
            "WHEN" => SyntaxKind::WHEN_KW,
            "THEN" => SyntaxKind::THEN_KW,
            "ELSE" => SyntaxKind::ELSE_KW,
            "END" => SyntaxKind::END_KW,
            "CAST" => SyntaxKind::CAST_KW,
            "FILTER" => SyntaxKind::FILTER_KW,
            "INTERVAL" => SyntaxKind::INTERVAL_KW,
            "ASC" => SyntaxKind::ASC_KW,
            "DESC" => SyntaxKind::DESC_KW,
            "NULLS" => SyntaxKind::NULLS_KW,
            "FIRST" => SyntaxKind::FIRST_KW,
            "LAST" => SyntaxKind::LAST_KW,
            "UPDATE" => SyntaxKind::UPDATE_KW,
            "SET" => SyntaxKind::SET_KW,
            "DELETE" => SyntaxKind::DELETE_KW,
            "USING" => SyntaxKind::USING_KW,
            "INSERT" => SyntaxKind::INSERT_KW,
            "INTO" => SyntaxKind::INTO_KW,
            "VALUES" => SyntaxKind::VALUES_KW,
            "RETURNING" => SyntaxKind::RETURNING_KW,
            "CREATE" => SyntaxKind::CREATE_KW,
            "TABLE" => SyntaxKind::TABLE_KW,
            "PRIMARY" => SyntaxKind::PRIMARY_KW,
            "KEY" => SyntaxKind::KEY_KW,
            "REFERENCES" => SyntaxKind::REFERENCES_KW,
            "UNIQUE" => SyntaxKind::UNIQUE_KW,
            "DEFAULT" => SyntaxKind::DEFAULT_KW,
            "CHECK" => SyntaxKind::CHECK_KW,
            "CONSTRAINT" => SyntaxKind::CONSTRAINT_KW,
            "FOREIGN" => SyntaxKind::FOREIGN_KW,
            _ => return None,
        })
    }

    /// Keywords that are allowed to be used as unquoted identifiers/aliases in SQL
    /// (e.g. `query`, `fn`, `mut`, `key`, `first`, `last`, `filter`, `materialized`, etc.)
    pub fn is_soft_ident(self) -> bool {
        matches!(
            self,
            SyntaxKind::IDENT
                | SyntaxKind::QUOTED_IDENT
                | SyntaxKind::EXPR_KW
                | SyntaxKind::FN_KW
                | SyntaxKind::QUERY_KW
                | SyntaxKind::MUT_KW
                | SyntaxKind::EXPORT_KW
                | SyntaxKind::IMPORT_KW
                | SyntaxKind::EXTERN_KW
                | SyntaxKind::STRICT_KW
                | SyntaxKind::IMMUTABLE_KW
                | SyntaxKind::STABLE_KW
                | SyntaxKind::VOLATILE_KW
                | SyntaxKind::AGG_KW
                | SyntaxKind::WINDOW_KW
                | SyntaxKind::RETURNS_KW
                | SyntaxKind::TYPE_KW
                | SyntaxKind::REQUIRES_KW
                | SyntaxKind::DOMAIN_KW
                | SyntaxKind::MATERIALIZED_KW
                | SyntaxKind::KEY_KW
                | SyntaxKind::FIRST_KW
                | SyntaxKind::LAST_KW
                | SyntaxKind::NULLS_KW
                | SyntaxKind::FILTER_KW
                | SyntaxKind::TABLE_KW
                | SyntaxKind::SET_KW
                | SyntaxKind::PARTITION_KW
                | SyntaxKind::ROWS_KW
                | SyntaxKind::RANGE_KW
                | SyntaxKind::GROUPS_KW
                | SyntaxKind::ROW_KW
                | SyntaxKind::CURRENT_KW
                | SyntaxKind::EXTRACT_KW
                | SyntaxKind::INTERVAL_KW
                | SyntaxKind::UNBOUNDED_KW
                | SyntaxKind::PRECEDING_KW
                | SyntaxKind::FOLLOWING_KW
        )
    }

    /// True for any identifier token or keyword token (used in `extern` function
    /// declarations and `returns table { ... }` column names where Postgres built-ins
    /// can share names with SQL keywords like `left`, `right`, `default`, `order`, etc.).
    pub fn is_ident_or_keyword(self) -> bool {
        if matches!(self, SyntaxKind::IDENT | SyntaxKind::QUOTED_IDENT) {
            return true;
        }
        (self as u16) >= (SyntaxKind::IMPORT_KW as u16)
            && (self as u16) <= (SyntaxKind::FOREIGN_KW as u16)
    }
}

impl From<SyntaxKind> for rowan::SyntaxKind {
    fn from(kind: SyntaxKind) -> Self {
        Self(kind as u16)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SqlmLanguage {}

impl Language for SqlmLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> Self::Kind {
        assert!(raw.0 < SyntaxKind::__LAST as u16);
        unsafe { std::mem::transmute::<u16, SyntaxKind>(raw.0) }
    }

    fn kind_to_raw(kind: Self::Kind) -> rowan::SyntaxKind {
        kind.into()
    }
}

pub type SyntaxNode = rowan::SyntaxNode<SqlmLanguage>;
pub type SyntaxToken = rowan::SyntaxToken<SqlmLanguage>;
pub type SyntaxElement = rowan::SyntaxElement<SqlmLanguage>;
