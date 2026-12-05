from __future__ import annotations

import re
from pathlib import Path
from typing import Literal

from sqlglot import exp
from sqlglot.errors import ParseError as SqlglotParseError

from sqlmod.ast_nodes import Definition, ImportItem, ImportStmt, Module, Param
from sqlmod.dialect import parse_sql_body
from sqlmod.errors import ParseError, Span

_IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


class _ModuleScanner:
    def __init__(self, source: str, path: Path) -> None:
        self.source = source
        self.path = path
        self.pos = 0
        self.n = len(source)

    def _line_col(self, pos: int) -> tuple[int, int]:
        line = self.source.count("\n", 0, pos) + 1
        last_nl = self.source.rfind("\n", 0, pos)
        col = pos - last_nl
        return line, col

    def span(self, start: int, end: int) -> Span:
        line, col = self._line_col(start)
        return Span(start=start, end=end, line=line, col=col, path=self.path)

    def error(self, msg: str, start: int | None = None) -> ParseError:
        s = self.pos if start is None else start
        return ParseError(msg, self.span(s, min(s + 1, self.n)))

    def skip_ws_and_comments(self) -> None:
        while self.pos < self.n:
            ch = self.source[self.pos]
            if ch.isspace():
                self.pos += 1
            elif self.source.startswith("--", self.pos):
                nl = self.source.find("\n", self.pos)
                self.pos = self.n if nl == -1 else nl + 1
            elif self.source.startswith("/*", self.pos):
                end = self.source.find("*/", self.pos + 2)
                if end == -1:
                    raise self.error("Unterminated block comment")
                self.pos = end + 2
            else:
                break

    def eof(self) -> bool:
        self.skip_ws_and_comments()
        return self.pos >= self.n

    def peek_char(self) -> str:
        self.skip_ws_and_comments()
        return self.source[self.pos] if self.pos < self.n else ""

    def peek_word(self) -> str | None:
        self.skip_ws_and_comments()
        m = _IDENT_RE.match(self.source, self.pos)
        return m.group(0) if m else None

    def read_ident(self, what: str = "identifier") -> tuple[str, Span]:
        self.skip_ws_and_comments()
        m = _IDENT_RE.match(self.source, self.pos)
        if not m:
            raise self.error(f"Expected {what}")
        start, end = m.span()
        self.pos = end
        return m.group(0), self.span(start, end)

    def expect_keyword(self, kw: str) -> Span:
        self.skip_ws_and_comments()
        m = _IDENT_RE.match(self.source, self.pos)
        if not m or m.group(0).lower() != kw.lower():
            raise self.error(f"Expected keyword '{kw}'")
        start, end = m.span()
        self.pos = end
        return self.span(start, end)

    def match_keyword(self, kw: str) -> bool:
        word = self.peek_word()
        if word is not None and word.lower() == kw.lower():
            self.pos += len(word)
            return True
        return False

    def expect_char(self, ch: str) -> None:
        self.skip_ws_and_comments()
        if self.pos >= self.n or self.source[self.pos] != ch:
            raise self.error(f"Expected '{ch}'")
        self.pos += 1

    def read_string(self) -> tuple[str, Span]:
        self.skip_ws_and_comments()
        start = self.pos
        if self.pos >= self.n or self.source[self.pos] not in ("'", '"'):
            raise self.error("Expected string literal")
        quote = self.source[self.pos]
        self.pos += 1
        chars: list[str] = []
        while self.pos < self.n:
            ch = self.source[self.pos]
            if ch == quote:
                if self.pos + 1 < self.n and self.source[self.pos + 1] == quote:
                    chars.append(quote)
                    self.pos += 2
                else:
                    self.pos += 1
                    return "".join(chars), self.span(start, self.pos)
            else:
                chars.append(ch)
                self.pos += 1
        raise self.error("Unterminated string literal", start)

    def read_balanced_parens(self) -> tuple[str, Span]:
        """Reads '(' ... ')' respecting nested parens, strings, and comments.
        Returns the inner text (excluding outer parens) and the full span.
        """
        self.skip_ws_and_comments()
        start = self.pos
        self.expect_char("(")
        inner_start = self.pos
        depth = 1
        while self.pos < self.n and depth > 0:
            ch = self.source[self.pos]
            if ch == "'":
                self.pos += 1
                while self.pos < self.n:
                    if self.source[self.pos] == "'":
                        if self.pos + 1 < self.n and self.source[self.pos + 1] == "'":
                            self.pos += 2
                        else:
                            self.pos += 1
                            break
                    else:
                        self.pos += 1
            elif ch == '"':
                self.pos += 1
                while self.pos < self.n:
                    if self.source[self.pos] == '"':
                        if self.pos + 1 < self.n and self.source[self.pos + 1] == '"':
                            self.pos += 2
                        else:
                            self.pos += 1
                            break
                    else:
                        self.pos += 1
            elif self.source.startswith("--", self.pos):
                nl = self.source.find("\n", self.pos)
                self.pos = self.n if nl == -1 else nl + 1
            elif self.source.startswith("/*", self.pos):
                end = self.source.find("*/", self.pos + 2)
                if end == -1:
                    raise self.error("Unterminated block comment", self.pos)
                self.pos = end + 2
            elif ch == "(":
                depth += 1
                self.pos += 1
            elif ch == ")":
                depth -= 1
                if depth == 0:
                    inner_end = self.pos
                    self.pos += 1
                    return self.source[inner_start:inner_end], self.span(
                        start, self.pos
                    )
                self.pos += 1
            else:
                self.pos += 1
        raise self.error("Unterminated '('", start)

    def parse_import(self) -> ImportStmt:
        self.skip_ws_and_comments()
        start = self.pos
        self.expect_keyword("from")
        source_path, _ = self.read_string()
        self.expect_keyword("import")
        items: list[ImportItem] = []
        while True:
            name, item_span = self.read_ident("imported function name")
            alias = None
            if self.match_keyword("as"):
                alias, _ = self.read_ident("import alias")
            items.append(ImportItem(name=name, alias=alias, span=item_span))
            if self.peek_char() == ",":
                self.pos += 1
            else:
                break
        self.expect_char(";")
        return ImportStmt(
            items=tuple(items),
            source=source_path,
            span=self.span(start, self.pos),
        )

    def parse_params(self) -> tuple[Param, ...]:
        inner, inner_span = self.read_balanced_parens()
        text = inner.strip()
        if not text:
            return ()

        # Split parameter list by top-level commas (respecting e.g. numeric(10, 2))
        parts: list[str] = []
        buf: list[str] = []
        depth = 0
        for ch in text:
            if ch == "(":
                depth += 1
                buf.append(ch)
            elif ch == ")":
                depth -= 1
                buf.append(ch)
            elif ch == "," and depth == 0:
                parts.append("".join(buf).strip())
                buf = []
            else:
                buf.append(ch)
        if buf:
            parts.append("".join(buf).strip())

        params: list[Param] = []
        seen_names: set[str] = set()
        for part in parts:
            if not part:
                raise ParseError("Empty parameter in parameter list", inner_span)
            m = re.match(r"^\$([A-Za-z_][A-Za-z0-9_]*)\s+(.+)$", part, re.DOTALL)
            if not m:
                raise ParseError(
                    f"Invalid parameter declaration {part!r}; expected '$name type[?]'",
                    inner_span,
                )
            pname = m.group(1)
            if pname in seen_names:
                raise ParseError(f"Duplicate parameter '${pname}'", inner_span)
            seen_names.add(pname)
            raw_type = m.group(2).strip()
            nullable = False
            if raw_type.endswith("?"):
                nullable = True
                raw_type = raw_type[:-1].strip()
            if not raw_type:
                raise ParseError(f"Missing type for parameter '${pname}'", inner_span)
            params.append(
                Param(name=pname, type_sql=raw_type, nullable=nullable, span=inner_span)
            )
        return tuple(params)

    def parse_definition(self) -> Definition:
        self.skip_ws_and_comments()
        start = self.pos
        exported = self.match_keyword("export")
        kw = self.peek_word()
        if kw is None:
            raise self.error("Expected 'fn', 'query', or 'mut'")
        kw_lower = kw.lower()
        if kw_lower not in ("fn", "query", "mut"):
            raise self.error(
                f"Unexpected token '{kw}'; expected 'fn', 'query', or 'mut'"
            )
        if exported and kw_lower != "fn":
            raise self.error(f"'export' is only valid on 'fn', not '{kw_lower}'", start)
        self.pos += len(kw)
        kind: Literal["fn", "query", "mut"] = kw_lower  # type: ignore[assignment]

        name, _ = self.read_ident(f"{kind} name")
        params = self.parse_params()
        self.expect_keyword("as")
        body_sql, body_span = self.read_balanced_parens()
        self.expect_char(";")

        try:
            body_ast = parse_sql_body(body_sql.strip())
        except SqlglotParseError as exc:
            raise ParseError(
                f"Failed to parse SQL body of {kind} '{name}': {exc}", body_span
            ) from exc

        # Enforce read-only vs DML rules
        if kind in ("fn", "query") and isinstance(
            body_ast, (exp.Insert, exp.Update, exp.Delete, exp.Merge)
        ):
            raise ParseError(
                f"{kind} '{name}' must be a read-only SELECT query, not {body_ast.key.upper()}",
                body_span,
            )
        if kind == "fn":
            # Also forbid data-modifying CTEs inside fn
            for cte in body_ast.find_all(exp.CTE):
                if isinstance(
                    cte.this, (exp.Insert, exp.Update, exp.Delete, exp.Merge)
                ):
                    raise ParseError(
                        f"fn '{name}' cannot contain data-modifying CTE '{cte.alias}'",
                        body_span,
                    )
        if kind == "mut" and not isinstance(
            body_ast, (exp.Insert, exp.Update, exp.Delete, exp.Merge)
        ):
            raise ParseError(
                f"mut '{name}' must be an INSERT, UPDATE, or DELETE statement",
                body_span,
            )

        return Definition(
            kind=kind,
            name=name,
            params=params,
            body=body_ast,
            body_sql=body_sql.strip(),
            exported=exported,
            span=self.span(start, self.pos),
        )


def parse_module(source: str, path: Path) -> Module:
    scanner = _ModuleScanner(source, path)
    imports: list[ImportStmt] = []
    definitions: list[Definition] = []
    seen_def = False

    while not scanner.eof():
        word = scanner.peek_word()
        if word is not None and word.lower() == "from":
            if seen_def:
                raise scanner.error(
                    "from ... import statements must appear before definitions"
                )
            imports.append(scanner.parse_import())
        else:
            seen_def = True
            definitions.append(scanner.parse_definition())

    by_name: dict[str, Definition] = {}
    for defn in definitions:
        if defn.name in by_name:
            raise ParseError(f"Duplicate definition '{defn.name}' in {path}", defn.span)
        by_name[defn.name] = defn

    return Module(
        path=path,
        imports=tuple(imports),
        definitions=tuple(definitions),
        by_name=by_name,
    )


def parse_module_file(path: Path) -> Module:
    resolved = path.resolve()
    return parse_module(resolved.read_text(encoding="utf-8"), resolved)
