from __future__ import annotations

import sqlglot
from sqlglot import exp
from sqlglot.dialects.postgres import Postgres
from sqlglot.tokens import TokenType


class SqlmodDialect(Postgres):
    """Postgres dialect extended with sqlmod's SQL body syntax:

    1. From-first clause ordering in true evaluation order:
       FROM ... [JOINs] [WHERE ...] [GROUP BY ...] [HAVING ...] SELECT ... [ORDER BY ...] [LIMIT/OFFSET]
    2. Bare function call as the body of a WITH CTE:
       WITH name AS [MATERIALIZED | NOT MATERIALIZED] fn_call(args...)
    """

    class Parser(Postgres.Parser):
        def _parse_cte(self) -> exp.CTE | exp.FunctionSpecification | None:
            index = self._index

            alias = self._parse_table_alias(self.ID_VAR_TOKENS)
            if not alias or not alias.this:
                self.raise_error("Expected CTE to have alias")

            key_expressions = (
                self._parse_wrapped_id_vars()
                if self._match_text_seq("USING", "KEY")
                else None
            )

            if not self._match(TokenType.ALIAS) and not self.OPTIONAL_ALIAS_TOKEN_CTE:
                self._retreat(index)
                return None

            comments = self._prev_comments

            if self._match_text_seq("NOT", "MATERIALIZED"):
                materialized = False
            elif self._match_text_seq("MATERIALIZED"):
                materialized = True
            else:
                materialized = None

            if self._match(TokenType.L_PAREN, advance=False):
                body = self._parse_wrapped(self._parse_statement)
            else:
                # Bare function call: `with nov as materialized spend_by_user(...)`
                body = self._parse_function()
                if body is None:
                    self.raise_error(
                        "Expected parenthesized query or function call in WITH binding"
                    )

            cte = self.expression(
                exp.CTE(
                    this=body,
                    alias=alias,
                    materialized=materialized,
                    key_expressions=key_expressions,
                ),
                comments=comments,
            )

            values = cte.this
            if isinstance(values, exp.Values):
                cte.set("this", self._values_to_select(values))

            return cte

        def _parse_select_query(
            self,
            nested: bool = False,
            table: bool = False,
            parse_subquery_alias: bool = True,
            parse_set_operation: bool = True,
        ) -> exp.Expr | None:
            cte = self._parse_with()

            if cte:
                this = self._parse_statement()

                if not this:
                    self.raise_error("Failed to parse any statement following CTE")
                    return cte

                while isinstance(this, exp.Subquery) and this.is_wrapper:
                    this = this.this

                assert this is not None
                if "with_" in this.arg_types:
                    if inner_cte := this.args.get("with_"):
                        cte.set("expressions", cte.expressions + inner_cte.expressions)
                        if inner_cte.args.get("recursive"):
                            cte.set("recursive", True)
                    this.set("with_", cte)
                else:
                    self.raise_error(f"{this.key} does not support CTE")
                    this = cte

                return this

            # Support from-first ordering:
            # FROM ... [JOINs] [WHERE ...] [GROUP BY ...] [HAVING ...] SELECT ... [ORDER BY ...] [LIMIT/OFFSET]
            from_ = (
                self._parse_from(joins=True, consume_pipe=True)
                if self._match(TokenType.FROM, advance=False)
                else None
            )
            laterals = list(iter(self._parse_lateral, None)) if from_ else None

            pre_where = None
            pre_group = None
            pre_having = None
            if from_ and not self._match(TokenType.SELECT, advance=False):
                # Parse optional WHERE, GROUP BY, HAVING before SELECT
                if self._match(TokenType.WHERE, advance=False):
                    pre_where = self._parse_where()
                if self._match(TokenType.GROUP_BY, advance=False):
                    pre_group = self._parse_group()
                if self._match(TokenType.HAVING, advance=False):
                    pre_having = self._parse_having()

            if self._match(TokenType.SELECT):
                comments = self._prev_comments
                hint = self._parse_hint()

                if self._next and not self._next.token_type == TokenType.DOT:
                    all_ = self._match(TokenType.ALL)
                    matched_distinct = self._match_set(self.DISTINCT_TOKENS)
                else:
                    all_, matched_distinct = None, False

                distinct: exp.Expr | None = (
                    self.expression(
                        exp.Distinct(
                            on=(
                                self._parse_value(values=False)
                                if self._match(TokenType.ON)
                                else None
                            )
                        )
                    )
                    if matched_distinct
                    else None
                )

                projections, exclude = self._parse_projections()

                this = self.expression(
                    exp.Select(
                        hint=hint,
                        distinct=distinct,
                        expressions=projections,
                        exclude=exclude,
                    )
                )
                this.comments = comments

                into = self._parse_into()
                if into:
                    this.set("into", into)

                if not from_:
                    from_ = self._parse_from()

                if from_:
                    # Move any joins parsed on from_.this up to Select.joins so
                    # downstream passes (qualify, etc.) see standard Select structure.
                    if from_.this and from_.this.args.get("joins"):
                        joins = from_.this.args.pop("joins")
                        this.set("joins", joins)
                    this.set("from_", from_)

                if pre_where:
                    this.set("where", pre_where)
                if pre_group:
                    this.set("group", pre_group)
                if pre_having:
                    this.set("having", pre_having)

                this = self._parse_query_modifiers(this)
            elif (table or nested) and self._match(TokenType.L_PAREN):
                comments = self._prev_comments
                this = self._parse_wrapped_select(table=table)

                if this:
                    this.add_comments(comments, prepend=True)

                self._match_r_paren()
                return self._parse_subquery(this, parse_alias=parse_subquery_alias)
            elif self._match(TokenType.VALUES, advance=False):
                this = self._parse_derived_table_values()
            elif from_:
                this = exp.select("*").from_(from_.this, copy=False)
                if from_.this and from_.this.args.get("joins"):
                    joins = from_.this.args.pop("joins")
                    this.set("joins", joins)
                if pre_where:
                    this.set("where", pre_where)
                if pre_group:
                    this.set("group", pre_group)
                if pre_having:
                    this.set("having", pre_having)
                this = self._parse_query_modifiers(this)
            else:
                this = None

            if laterals and isinstance(this, exp.Select):
                this.set("laterals", [*laterals, *(this.args.get("laterals") or [])])

            return self._parse_set_operations(this) if parse_set_operation else this


def parse_sql_body(sql: str) -> exp.Expr:
    return sqlglot.parse_one(sql, read=SqlmodDialect)
