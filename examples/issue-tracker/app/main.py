from __future__ import annotations

import asyncio
import os
from contextlib import asynccontextmanager
from dataclasses import asdict
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Literal

import asyncpg
from fastapi import FastAPI, HTTPException, Query
from fastapi.responses import FileResponse
from pydantic import BaseModel, Field

from app.db import queries

ROOT_DIR = Path(__file__).resolve().parent.parent
SCHEMA_PATH = ROOT_DIR / ".sqlm" / "schema.sql"
STATIC_DIR = Path(__file__).resolve().parent / "static"

DATABASE_URL = os.getenv(
    "DATABASE_URL",
    "postgres://postgres:postgres@localhost:5432/postgres",
)

StatusType = Literal["open", "in_progress", "done"]
PriorityType = Literal["low", "medium", "high", "urgent"]


class UpsertProjectBody(BaseModel):
    slug: str = Field(min_length=1, max_length=60, pattern=r"^[a-z0-9][a-z0-9-]*$")
    name: str = Field(min_length=1, max_length=120)
    description: str = Field(default="", max_length=500)


class CreateIssueBody(BaseModel):
    title: str = Field(min_length=1, max_length=200)
    body: str = Field(default="", max_length=5000)
    status: StatusType = "open"
    priority: PriorityType = "medium"
    assignee: str | None = Field(default=None, max_length=80)
    due_at: datetime | None = None
    label_ids: list[int] = Field(default_factory=list)


class UpdateIssueBody(BaseModel):
    title: str | None = Field(default=None, min_length=1, max_length=200)
    body: str | None = Field(default=None, max_length=5000)
    status: StatusType | None = None
    priority: PriorityType | None = None
    assignee: str | None = None
    due_at: datetime | None = None
    clear_assignee: bool = False
    clear_due_at: bool = False


class UpsertLabelBody(BaseModel):
    name: str = Field(min_length=1, max_length=40)
    color: str = Field(default="#6366f1", pattern=r"^#[0-9a-fA-F]{6}$")


class CreateCommentBody(BaseModel):
    author: str = Field(min_length=1, max_length=80)
    body: str = Field(min_length=1, max_length=4000)


def _clean_opt(val: str | None) -> str | None:
    if val is None:
        return None
    stripped = val.strip()
    return stripped if stripped else None


async def _wait_for_pool() -> asyncpg.Pool:
    last_err: Exception | None = None
    for _ in range(30):
        try:
            return await asyncpg.create_pool(DATABASE_URL, min_size=1, max_size=10)
        except Exception as exc:
            last_err = exc
            await asyncio.sleep(0.5)
    raise RuntimeError(f"Could not connect to Postgres at {DATABASE_URL}: {last_err}")


async def _seed_if_empty(conn: asyncpg.Connection) -> None:
    if await queries.list_projects(conn):
        return

    now = datetime.now(timezone.utc)

    core = await queries.upsert_project(
        conn,
        slug="core",
        name="Core Compiler",
        description="Type-checker, SQL inliner, and codegen targets.",
    )
    web = await queries.upsert_project(
        conn,
        slug="website",
        name="Docs & Website",
        description="Landing page, reference docs, and runnable examples.",
    )

    bug = await queries.upsert_label(conn, project_id=core.id, name="bug", color="#ef4444")
    feat = await queries.upsert_label(conn, project_id=core.id, name="feature", color="#6366f1")
    perf = await queries.upsert_label(conn, project_id=core.id, name="perf", color="#f59e0b")
    dx = await queries.upsert_label(conn, project_id=core.id, name="dx", color="#10b981")

    docs = await queries.upsert_label(conn, project_id=web.id, name="docs", color="#0ea5e9")
    design = await queries.upsert_label(conn, project_id=web.id, name="design", color="#ec4899")

    i1 = await queries.create_issue(
        conn,
        project_id=core.id,
        title="Support ON CONFLICT DO UPDATE with excluded row scope",
        body="Validate target columns and expose `excluded.*` with the target table's row type inside `DO UPDATE SET` and its `WHERE` clause.",
        status="done",
        priority="high",
        assignee="alice",
        due_at=now - timedelta(days=2),
    )
    await queries.add_label_to_issue(conn, issue_id=i1.id, label_id=feat.id)
    await queries.add_comment(
        conn,
        issue_id=i1.id,
        author="alice",
        body="Landed parser, type-checker, and SQL formatting for both `DO NOTHING` and `DO UPDATE`.",
    )

    i2 = await queries.create_issue(
        conn,
        project_id=core.id,
        title="Add incremental hover caching in LSP for large monorepos",
        body="Re-checking all modules on every keystroke starts to feel sluggish past ~150 `.sqlm` files.",
        status="in_progress",
        priority="urgent",
        assignee="bob",
        due_at=now - timedelta(days=1),
    )
    await queries.add_label_to_issue(conn, issue_id=i2.id, label_id=perf.id)
    await queries.add_label_to_issue(conn, issue_id=i2.id, label_id=dx.id)
    await queries.add_comment(
        conn,
        issue_id=i2.id,
        author="bob",
        body="Profiling shows 70% of latency is re-parsing unchanged imports. Caching per-file CSTs next.",
    )

    i3 = await queries.create_issue(
        conn,
        project_id=core.id,
        title="Reject ambiguous unqualified columns across multi-table JOINs",
        body="When two joined relations share a column name like `id`, emit a diagnostic naming both candidate tables.",
        status="open",
        priority="high",
        due_at=now + timedelta(days=3),
    )
    await queries.add_label_to_issue(conn, issue_id=i3.id, label_id=bug.id)
    await queries.add_label_to_issue(conn, issue_id=i3.id, label_id=dx.id)

    i4 = await queries.create_issue(
        conn,
        project_id=core.id,
        title="Emit py.typed marker when generating Python packages",
        body="Helps downstream mypy/pyright projects pick up generated asyncpg dataclasses automatically.",
        status="open",
        priority="low",
        assignee="carol",
        due_at=now + timedelta(days=10),
    )
    await queries.add_label_to_issue(conn, issue_id=i4.id, label_id=feat.id)

    w1 = await queries.create_issue(
        conn,
        project_id=web.id,
        title="Add Python FastAPI + asyncpg CRUD walkthrough",
        body="Showcase row-polymorphic `active()` helpers, soft-delete trash/restore, and `ON CONFLICT` upserts.",
        status="in_progress",
        priority="medium",
        assignee="alice",
        due_at=now + timedelta(days=2),
    )
    await queries.add_label_to_issue(conn, issue_id=w1.id, label_id=docs.id)

    w2 = await queries.create_issue(
        conn,
        project_id=web.id,
        title="Polish mobile layout for package registry guide",
        body="Code blocks overflow slightly below 380px viewport width.",
        status="open",
        priority="low",
        due_at=now - timedelta(hours=12),
    )
    await queries.add_label_to_issue(conn, issue_id=w2.id, label_id=design.id)


@asynccontextmanager
async def lifespan(app: FastAPI):
    pool = await _wait_for_pool()
    async with pool.acquire() as conn:
        await conn.execute(SCHEMA_PATH.read_text(encoding="utf-8"))
        async with conn.transaction():
            await _seed_if_empty(conn)
    app.state.pool = pool
    try:
        yield
    finally:
        await pool.close()


app = FastAPI(title="sqlm Issue Tracker", lifespan=lifespan)


def _pool() -> asyncpg.Pool:
    return app.state.pool


@app.get("/")
async def index() -> FileResponse:
    return FileResponse(STATIC_DIR / "index.html")


@app.get("/api/projects")
async def get_projects():
    async with _pool().acquire() as conn:
        rows = await queries.list_projects(conn)
        return [asdict(r) for r in rows]


@app.post("/api/projects", status_code=201)
async def create_or_update_project(body: UpsertProjectBody):
    async with _pool().acquire() as conn:
        project = await queries.upsert_project(
            conn,
            slug=body.slug.strip().lower(),
            name=body.name.strip(),
            description=body.description.strip(),
        )
        return asdict(project)


@app.get("/api/projects/{project_id}/summary")
async def get_project_summary(project_id: int):
    async with _pool().acquire() as conn:
        summary = await queries.project_summary(conn, project_id=project_id)
        return asdict(summary)


@app.get("/api/projects/{project_id}/issues")
async def get_project_issues(
    project_id: int,
    status: str | None = Query(default=None),
    priority: str | None = Query(default=None),
    assignee: str | None = Query(default=None),
    label: str | None = Query(default=None),
    search: str | None = Query(default=None),
):
    async with _pool().acquire() as conn:
        issues = await queries.list_issues(
            conn,
            project_id=project_id,
            status=_clean_opt(status),
            priority=_clean_opt(priority),
            assignee=_clean_opt(assignee),
            label=_clean_opt(label),
            search=_clean_opt(search),
        )
        label_links = await queries.list_project_issue_labels(conn, project_id=project_id)
        labels_by_issue: dict[int, list[dict]] = {}
        for link in label_links:
            labels_by_issue.setdefault(link.issue_id, []).append(
                {"id": link.label_id, "name": link.name, "color": link.color}
            )
        return [
            {**asdict(issue), "labels": labels_by_issue.get(issue.id, [])}
            for issue in issues
        ]


@app.get("/api/projects/{project_id}/trash")
async def get_deleted_issues(project_id: int):
    async with _pool().acquire() as conn:
        rows = await queries.list_deleted_issues(conn, project_id=project_id)
        return [asdict(r) for r in rows]


@app.post("/api/projects/{project_id}/issues", status_code=201)
async def create_issue(project_id: int, body: CreateIssueBody):
    async with _pool().acquire() as conn:
        async with conn.transaction():
            issue = await queries.create_issue(
                conn,
                project_id=project_id,
                title=body.title.strip(),
                body=body.body.strip(),
                status=body.status,
                priority=body.priority,
                assignee=_clean_opt(body.assignee),
                due_at=body.due_at,
            )
            for label_id in body.label_ids:
                await queries.add_label_to_issue(conn, issue_id=issue.id, label_id=label_id)
            hydrated = await queries.get_issue(conn, issue_id=issue.id)
            assert hydrated is not None
            labels = await queries.list_labels_for_issue(conn, issue_id=issue.id)
            return {
                **asdict(hydrated),
                "labels": [asdict(l) for l in labels],
            }


@app.get("/api/issues/{issue_id}")
async def get_issue_detail(issue_id: int):
    async with _pool().acquire() as conn:
        issue = await queries.get_issue(conn, issue_id=issue_id)
        if issue is None:
            raise HTTPException(status_code=404, detail="Issue not found")
        labels = await queries.list_labels_for_issue(conn, issue_id=issue_id)
        comments = await queries.list_comments(conn, issue_id=issue_id)
        return {
            **asdict(issue),
            "labels": [asdict(l) for l in labels],
            "comments": [asdict(c) for c in comments],
        }


@app.patch("/api/issues/{issue_id}")
async def patch_issue(issue_id: int, body: UpdateIssueBody):
    async with _pool().acquire() as conn:
        cur = await queries.get_issue(conn, issue_id=issue_id)
        if cur is None:
            raise HTTPException(status_code=404, detail="Issue not found")

        assignee = None if body.clear_assignee else (
            _clean_opt(body.assignee) if body.assignee is not None else cur.assignee
        )
        due_at = None if body.clear_due_at else (
            body.due_at if body.due_at is not None else cur.due_at
        )

        updated = await queries.update_issue(
            conn,
            issue_id=issue_id,
            title=body.title.strip() if body.title is not None else cur.title,
            body=body.body.strip() if body.body is not None else cur.body,
            status=body.status if body.status is not None else cur.status,
            priority=body.priority if body.priority is not None else cur.priority,
            assignee=assignee,
            due_at=due_at,
        )
        if updated is None:
            raise HTTPException(status_code=404, detail="Issue not found")
        hydrated = await queries.get_issue(conn, issue_id=issue_id)
        assert hydrated is not None
        labels = await queries.list_labels_for_issue(conn, issue_id=issue_id)
        comments = await queries.list_comments(conn, issue_id=issue_id)
        return {
            **asdict(hydrated),
            "labels": [asdict(l) for l in labels],
            "comments": [asdict(c) for c in comments],
        }


@app.delete("/api/issues/{issue_id}")
async def soft_delete_issue(issue_id: int):
    async with _pool().acquire() as conn:
        row = await queries.soft_delete_issue(conn, issue_id=issue_id)
        if row is None:
            raise HTTPException(status_code=404, detail="Issue not found")
        return asdict(row)


@app.post("/api/issues/{issue_id}/restore")
async def restore_issue(issue_id: int):
    async with _pool().acquire() as conn:
        row = await queries.restore_issue(conn, issue_id=issue_id)
        if row is None:
            raise HTTPException(status_code=404, detail="Deleted issue not found")
        return asdict(row)


@app.delete("/api/issues/{issue_id}/permanent")
async def hard_delete_issue(issue_id: int):
    async with _pool().acquire() as conn:
        row = await queries.hard_delete_issue(conn, issue_id=issue_id)
        if row is None:
            raise HTTPException(status_code=404, detail="Deleted issue not found")
        return asdict(row)


@app.get("/api/projects/{project_id}/labels")
async def get_project_labels(project_id: int):
    async with _pool().acquire() as conn:
        rows = await queries.list_project_labels(conn, project_id=project_id)
        return [asdict(r) for r in rows]


@app.post("/api/projects/{project_id}/labels", status_code=201)
async def create_or_update_label(project_id: int, body: UpsertLabelBody):
    async with _pool().acquire() as conn:
        label = await queries.upsert_label(
            conn,
            project_id=project_id,
            name=body.name.strip().lower(),
            color=body.color.lower(),
        )
        return asdict(label)


@app.put("/api/issues/{issue_id}/labels/{label_id}")
async def attach_label(issue_id: int, label_id: int):
    async with _pool().acquire() as conn:
        await queries.add_label_to_issue(conn, issue_id=issue_id, label_id=label_id)
        labels = await queries.list_labels_for_issue(conn, issue_id=issue_id)
        return [asdict(l) for l in labels]


@app.delete("/api/issues/{issue_id}/labels/{label_id}")
async def detach_label(issue_id: int, label_id: int):
    async with _pool().acquire() as conn:
        await queries.remove_label_from_issue(conn, issue_id=issue_id, label_id=label_id)
        labels = await queries.list_labels_for_issue(conn, issue_id=issue_id)
        return [asdict(l) for l in labels]


@app.post("/api/issues/{issue_id}/comments", status_code=201)
async def create_comment(issue_id: int, body: CreateCommentBody):
    async with _pool().acquire() as conn:
        comment = await queries.add_comment(
            conn,
            issue_id=issue_id,
            author=body.author.strip(),
            body=body.body.strip(),
        )
        return asdict(comment)


@app.delete("/api/comments/{comment_id}")
async def delete_comment(comment_id: int):
    async with _pool().acquire() as conn:
        row = await queries.soft_delete_comment(conn, comment_id=comment_id)
        if row is None:
            raise HTTPException(status_code=404, detail="Comment not found")
        return asdict(row)
