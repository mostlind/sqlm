from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class Span:
    start: int
    end: int
    line: int
    col: int
    path: Path | None = None

    def format_location(self) -> str:
        loc = f"{self.line}:{self.col}"
        if self.path is not None:
            return f"{self.path}:{loc}"
        return loc


class SqlmError(Exception):
    def __init__(self, message: str, span: Span | None = None) -> None:
        self.message = message
        self.span = span
        prefix = f"{span.format_location()}: " if span else ""
        super().__init__(f"{prefix}{message}")


class ParseError(SqlmError):
    pass


class ResolveError(SqlmError):
    pass


class TypeCheckError(SqlmError):
    pass


class CompileError(SqlmError):
    pass
