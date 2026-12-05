from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

from sqlmod.ast_nodes import Definition, Module
from sqlmod.errors import ResolveError
from sqlmod.parser import parse_module_file
from sqlmod.schema import Schema

POSTGRES_SRFS: frozenset[str] = frozenset(
    {
        "unnest",
        "explode",
        "generate_series",
        "exploding_generate_series",
        "generate_subscripts",
        "json_each",
        "json_each_text",
        "jsonb_each",
        "jsonb_each_text",
        "json_array_elements",
        "json_array_elements_text",
        "jsonb_array_elements",
        "jsonb_array_elements_text",
        "json_object_keys",
        "jsonb_object_keys",
        "json_to_recordset",
        "jsonb_to_recordset",
        "json_populate_recordset",
        "jsonb_populate_recordset",
        "regexp_matches",
        "regexp_split_to_table",
        "string_to_table",
    }
)


@dataclass(frozen=True)
class ResolvedFn:
    module_path: Path
    definition: Definition


@dataclass(frozen=True)
class ResolvedProject:
    schema: Schema
    modules: dict[Path, Module]
    fn_env: dict[Path, dict[str, ResolvedFn]]

    def get_fn(self, module_path: Path, name: str) -> ResolvedFn | None:
        return self.fn_env.get(module_path, {}).get(name)


def resolve_project(entry_paths: list[Path], schema: Schema) -> ResolvedProject:
    modules: dict[Path, Module] = {}
    visiting: list[Path] = []
    visited: set[Path] = set()

    def load(path: Path) -> Module:
        resolved = path.resolve()
        if resolved in visiting:
            cycle_start = visiting.index(resolved)
            cycle = " -> ".join(p.name for p in [*visiting[cycle_start:], resolved])
            raise ResolveError(f"Import cycle detected: {cycle}")
        if resolved in visited:
            return modules[resolved]
        if not resolved.exists():
            raise ResolveError(f"Module file not found: {resolved}")

        visiting.append(resolved)
        mod = parse_module_file(resolved)
        modules[resolved] = mod

        for imp in mod.imports:
            target_path = (resolved.parent / imp.source).resolve()
            if not target_path.exists():
                raise ResolveError(
                    f"Imported module '{imp.source}' not found (resolved to {target_path})",
                    imp.span,
                )
            load(target_path)

        visiting.pop()
        visited.add(resolved)
        return mod

    for entry in entry_paths:
        load(entry)

    # Build per-module function environments and validate names
    fn_env: dict[Path, dict[str, ResolvedFn]] = {}
    for mod_path, mod in modules.items():
        env: dict[str, ResolvedFn] = {}

        # Local definitions
        for defn in mod.definitions:
            if defn.kind == "fn":
                if defn.name in schema.tables:
                    raise ResolveError(
                        f"fn '{defn.name}' collides with schema table '{defn.name}'",
                        defn.span,
                    )
                env[defn.name] = ResolvedFn(module_path=mod_path, definition=defn)

        # Imported functions
        for imp in mod.imports:
            target_path = (mod_path.parent / imp.source).resolve()
            target_mod = modules[target_path]
            for item in imp.items:
                target_def = target_mod.by_name.get(item.name)
                if target_def is None:
                    raise ResolveError(
                        f"'{item.name}' is not defined in '{imp.source}'", item.span
                    )
                if target_def.kind != "fn" or not target_def.exported:
                    raise ResolveError(
                        f"'{item.name}' is not an exported fn in '{imp.source}'",
                        item.span,
                    )
                local_name = item.local_name
                if local_name in schema.tables:
                    raise ResolveError(
                        f"Imported fn '{local_name}' collides with schema table '{local_name}'",
                        item.span,
                    )
                if local_name in env or local_name in mod.by_name:
                    raise ResolveError(
                        f"Name '{local_name}' is already defined or imported in {mod_path.name}",
                        item.span,
                    )
                env[local_name] = ResolvedFn(
                    module_path=target_path, definition=target_def
                )

        fn_env[mod_path] = env

    return ResolvedProject(schema=schema, modules=modules, fn_env=fn_env)
