from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal

from sqlglot import exp

from sqlmod.errors import Span


@dataclass(frozen=True)
class Param:
    name: str
    type_sql: str
    nullable: bool = False
    span: Span | None = None


@dataclass(frozen=True)
class ImportItem:
    name: str
    alias: str | None = None
    span: Span | None = None

    @property
    def local_name(self) -> str:
        return self.alias if self.alias is not None else self.name


@dataclass(frozen=True)
class ImportStmt:
    items: tuple[ImportItem, ...]
    source: str
    span: Span | None = None


@dataclass(frozen=True)
class Definition:
    kind: Literal["fn", "query", "mut"]
    name: str
    params: tuple[Param, ...]
    body: exp.Expr
    body_sql: str
    exported: bool = False
    span: Span | None = None


@dataclass(frozen=True)
class Module:
    path: Path
    imports: tuple[ImportStmt, ...] = ()
    definitions: tuple[Definition, ...] = ()
    by_name: dict[str, Definition] = field(default_factory=dict)

    def __post_init__(self) -> None:
        if not self.by_name and self.definitions:
            object.__setattr__(
                self, "by_name", {d.name: d for d in self.definitions}
            )
