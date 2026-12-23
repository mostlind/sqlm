use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rowan::TextRange;

use crate::ast::{
    CallExpr, ConflictAction, ConflictTarget, Cte, CteBody, DefKind, Definition, DeleteStmt, Expr,
    InsertStmt, JoinClause, JoinKind, Literal, OnConflictClause, OrderItem, Param, SelectItem,
    SelectStmt, SetOpStmt, Stmt, TableAlias, TableFactor, UpdateStmt, WithClause, sql_ident,
    sql_qualified_ident, table_default_alias,
};
use crate::diagnostic::Diagnostic;
use crate::dialect::{Dialect, Volatility};
use crate::resolver::{ResolvedProject, TableLookup, is_postgres_srf};
use crate::schema::TableSchema;
use crate::types::{Signature, TypeChecker, normalize_pg_type};

fn is_volatile_expr_in(
    expr: &Expr,
    project: &ResolvedProject,
    module_path: &Path,
    visiting: &mut HashSet<(PathBuf, String)>,
) -> bool {
    match expr {
        Expr::Call(c) => {
            if let Some((_, overloads)) = project.get_extern(module_path, &c.name) {
                if overloads.iter().any(|e| e.volatility == Volatility::Volatile) {
                    return true;
                }
            } else if let Some((target_path, def)) = project.get_fn(module_path, &c.name) {
                let key = (target_path.clone(), def.name.clone());
                if visiting.insert(key) {
                    let body_volatile = def.expr_body.as_ref().is_some_and(|b| {
                        is_volatile_expr_in(b, project, target_path, visiting)
                    }) || def.body.as_ref().is_some_and(|s| {
                        is_volatile_stmt_in(s, project, target_path, visiting)
                    });
                    if body_volatile {
                        return true;
                    }
                }
            } else if project.dialect.is_volatile_builtin(&c.name) {
                return true;
            }
            c.args
                .iter()
                .any(|a| is_volatile_expr_in(a, project, module_path, visiting))
        }
        Expr::Paren { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Extract { expr: inner, .. } => {
            is_volatile_expr_in(inner, project, module_path, visiting)
        }
        Expr::Binary { left, right, .. } => {
            is_volatile_expr_in(left, project, module_path, visiting)
                || is_volatile_expr_in(right, project, module_path, visiting)
        }
        Expr::IsNull { expr, .. } => is_volatile_expr_in(expr, project, module_path, visiting),
        Expr::InList { expr, list, .. } => {
            is_volatile_expr_in(expr, project, module_path, visiting)
                || list
                    .iter()
                    .any(|e| is_volatile_expr_in(e, project, module_path, visiting))
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            is_volatile_expr_in(expr, project, module_path, visiting)
                || is_volatile_expr_in(low, project, module_path, visiting)
                || is_volatile_expr_in(high, project, module_path, visiting)
        }
        Expr::Filter {
            agg, where_expr, ..
        } => {
            is_volatile_expr_in(agg, project, module_path, visiting)
                || is_volatile_expr_in(where_expr, project, module_path, visiting)
        }
        Expr::Over {
            expr,
            partition_by,
            order_by,
            ..
        } => {
            is_volatile_expr_in(expr, project, module_path, visiting)
                || partition_by
                    .iter()
                    .any(|e| is_volatile_expr_in(e, project, module_path, visiting))
                || order_by
                    .iter()
                    .any(|o| is_volatile_expr_in(&o.expr, project, module_path, visiting))
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
            ..
        } => {
            operand
                .as_deref()
                .is_some_and(|e| is_volatile_expr_in(e, project, module_path, visiting))
                || whens.iter().any(|(c, t)| {
                    is_volatile_expr_in(c, project, module_path, visiting)
                        || is_volatile_expr_in(t, project, module_path, visiting)
                })
                || else_expr
                    .as_deref()
                    .is_some_and(|e| is_volatile_expr_in(e, project, module_path, visiting))
        }
        Expr::Exists { stmt, .. } | Expr::Subquery { stmt, .. } => {
            is_volatile_stmt_in(stmt, project, module_path, visiting)
        }
        _ => false,
    }
}

fn is_volatile_tf_in(
    tf: &TableFactor,
    project: &ResolvedProject,
    module_path: &Path,
    visiting: &mut HashSet<(PathBuf, String)>,
) -> bool {
    match tf {
        TableFactor::FnCall { call, .. } => {
            is_volatile_expr_in(&Expr::Call(call.clone()), project, module_path, visiting)
        }
        TableFactor::Subquery { stmt, .. } => {
            is_volatile_stmt_in(stmt, project, module_path, visiting)
        }
        TableFactor::Table { .. } | TableFactor::Param { .. } => false,
    }
}

fn is_volatile_stmt_in(
    stmt: &Stmt,
    project: &ResolvedProject,
    module_path: &Path,
    visiting: &mut HashSet<(PathBuf, String)>,
) -> bool {
    match stmt {
        Stmt::SetOp(so) => {
            is_volatile_stmt_in(&so.left, project, module_path, visiting)
                || is_volatile_stmt_in(&so.right, project, module_path, visiting)
        }
        Stmt::Select(s) => {
            if let Some(w) = &s.with {
                for cte in &w.ctes {
                    let v = match &cte.body {
                        CteBody::Stmt(inner) => {
                            is_volatile_stmt_in(inner, project, module_path, visiting)
                        }
                        CteBody::Call(c) => is_volatile_expr_in(
                            &Expr::Call(c.clone()),
                            project,
                            module_path,
                            visiting,
                        ),
                    };
                    if v {
                        return true;
                    }
                }
            }
            s.projection.iter().any(|si| match si {
                SelectItem::Expr { expr, .. } => {
                    is_volatile_expr_in(expr, project, module_path, visiting)
                }
                _ => false,
            }) || s
                .from
                .iter()
                .any(|tf| is_volatile_tf_in(tf, project, module_path, visiting))
                || s.joins.iter().any(|j| {
                    is_volatile_tf_in(&j.table, project, module_path, visiting)
                        || j.on
                            .as_ref()
                            .is_some_and(|e| is_volatile_expr_in(e, project, module_path, visiting))
                })
                || s.selection
                    .as_ref()
                    .is_some_and(|e| is_volatile_expr_in(e, project, module_path, visiting))
                || s.group_by
                    .iter()
                    .any(|e| is_volatile_expr_in(e, project, module_path, visiting))
                || s.having
                    .as_ref()
                    .is_some_and(|e| is_volatile_expr_in(e, project, module_path, visiting))
                || s.order_by
                    .iter()
                    .any(|o| is_volatile_expr_in(&o.expr, project, module_path, visiting))
        }
        _ => false,
    }
}

fn has_column_ref(expr: &Expr) -> bool {
    match expr {
        Expr::Column { .. } => true,
        Expr::Call(c) => c.args.iter().any(has_column_ref),
        Expr::Paren { inner, .. } | Expr::Unary { expr: inner, .. } | Expr::Cast { expr: inner, .. } => {
            has_column_ref(inner)
        }
        Expr::Binary { left, right, .. } => has_column_ref(left) || has_column_ref(right),
        Expr::IsNull { expr, .. } => has_column_ref(expr),
        Expr::InList { expr, list, .. } => has_column_ref(expr) || list.iter().any(has_column_ref),
        Expr::Filter { agg, where_expr, .. } => {
            has_column_ref(agg) || has_column_ref(where_expr)
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
            ..
        } => {
            operand.as_deref().is_some_and(has_column_ref)
                || whens
                    .iter()
                    .any(|(c, t)| has_column_ref(c) || has_column_ref(t))
                || else_expr.as_deref().is_some_and(has_column_ref)
        }
        _ => false,
    }
}

fn coerce_arg(arg: &Expr, param: &Param) -> Expr {
    if let Expr::Literal {
        value: Literal::String(s),
        range,
    } = arg
    {
        let dialect = Dialect::builtin_pg();
        let norm = dialect.normalize_type(&param.type_sql);
        if norm != "text" && dialect.is_string_literal_coercible(&norm) {
            return Expr::TypedLiteral {
                type_sql: norm,
                value: s.clone(),
                range: *range,
            };
        }
    }
    arg.clone()
}

fn is_dml_cte(cte: &Cte) -> bool {
    matches!(
        cte.body,
        CteBody::Stmt(ref s)
            if matches!(**s, Stmt::Update(_) | Stmt::Delete(_) | Stmt::Insert(_))
    )
}

fn normalize_ctes_stmt(stmt: &mut Stmt) {
    if let Stmt::SetOp(so) = stmt {
        normalize_ctes_stmt(&mut so.left);
        normalize_ctes_stmt(&mut so.right);
        return;
    }
    let with_opt = match stmt {
        Stmt::Select(s) => &mut s.with,
        Stmt::Update(u) => &mut u.with,
        Stmt::Delete(d) => &mut d.with,
        Stmt::Insert(i) => &mut i.with,
        Stmt::SetOp(_) => unreachable!(),
    };
    if let Some(w) = with_opt {
        for cte in &mut w.ctes {
            if cte.materialized.is_none() && !is_dml_cte(cte) {
                cte.materialized = Some(false);
            }
            if let CteBody::Stmt(s) = &mut cte.body {
                normalize_ctes_stmt(s);
            }
        }
    }
    match stmt {
        Stmt::Select(s) => {
            for tf in &mut s.from {
                normalize_ctes_tf(tf);
            }
            for j in &mut s.joins {
                normalize_ctes_tf(&mut j.table);
            }
        }
        Stmt::Update(u) => {
            for tf in &mut u.from {
                normalize_ctes_tf(tf);
            }
            for j in &mut u.joins {
                normalize_ctes_tf(&mut j.table);
            }
        }
        Stmt::Delete(d) => {
            for tf in &mut d.using {
                normalize_ctes_tf(tf);
            }
        }
        Stmt::Insert(i) => {
            if let Some(q) = &mut i.query {
                normalize_ctes_stmt(q);
            }
        }
        Stmt::SetOp(_) => unreachable!(),
    }
}

fn normalize_ctes_tf(tf: &mut TableFactor) {
    if let TableFactor::Subquery { stmt, .. } = tf {
        normalize_ctes_stmt(stmt);
    }
}

fn contains_materialized_cte(stmt: &Stmt) -> bool {
    if let Stmt::SetOp(so) = stmt {
        return contains_materialized_cte(&so.left) || contains_materialized_cte(&so.right);
    }
    let with_opt = match stmt {
        Stmt::Select(s) => &s.with,
        Stmt::Update(u) => &u.with,
        Stmt::Delete(d) => &d.with,
        Stmt::Insert(i) => &i.with,
        Stmt::SetOp(_) => unreachable!(),
    };
    if let Some(w) = with_opt {
        for cte in &w.ctes {
            if cte.materialized == Some(true) {
                return true;
            }
            if let CteBody::Stmt(s) = &cte.body {
                if contains_materialized_cte(s) {
                    return true;
                }
            }
        }
    }
    match stmt {
        Stmt::Select(s) => {
            s.from.iter().any(contains_materialized_tf)
                || s.joins.iter().any(|j| contains_materialized_tf(&j.table))
        }
        Stmt::Update(u) => {
            u.from.iter().any(contains_materialized_tf)
                || u.joins.iter().any(|j| contains_materialized_tf(&j.table))
        }
        Stmt::Delete(d) => d.using.iter().any(contains_materialized_tf),
        Stmt::Insert(i) => i.query.as_deref().is_some_and(contains_materialized_cte),
        Stmt::SetOp(_) => unreachable!(),
    }
}

fn contains_materialized_tf(tf: &TableFactor) -> bool {
    match tf {
        TableFactor::Subquery { stmt, .. } => contains_materialized_cte(stmt),
        _ => false,
    }
}

fn substitute_expr(expr: &Expr, map: &HashMap<String, Expr>) -> Expr {
    match expr {
        Expr::Param { name, .. } => map.get(name).cloned().unwrap_or_else(|| expr.clone()),
        Expr::Paren { inner, range } => Expr::Paren {
            inner: Box::new(substitute_expr(inner, map)),
            range: *range,
        },
        Expr::Unary { op, expr, range } => Expr::Unary {
            op: op.clone(),
            expr: Box::new(substitute_expr(expr, map)),
            range: *range,
        },
        Expr::Binary {
            left,
            op,
            right,
            range,
        } => Expr::Binary {
            left: Box::new(substitute_expr(left, map)),
            op: op.clone(),
            right: Box::new(substitute_expr(right, map)),
            range: *range,
        },
        Expr::IsNull {
            expr,
            negated,
            target,
            range,
        } => Expr::IsNull {
            expr: Box::new(substitute_expr(expr, map)),
            negated: *negated,
            target: target.clone(),
            range: *range,
        },
        Expr::InList {
            expr,
            negated,
            list,
            range,
        } => Expr::InList {
            expr: Box::new(substitute_expr(expr, map)),
            negated: *negated,
            list: list.iter().map(|e| substitute_expr(e, map)).collect(),
            range: *range,
        },
        Expr::Cast {
            expr,
            type_sql,
            range,
        } => Expr::Cast {
            expr: Box::new(substitute_expr(expr, map)),
            type_sql: type_sql.clone(),
            range: *range,
        },
        Expr::Call(c) => Expr::Call(CallExpr {
            name: c.name.clone(),
            raw_name: c.raw_name.clone(),
            distinct: c.distinct,
            args: c.args.iter().map(|a| substitute_expr(a, map)).collect(),
            order_by: c
                .order_by
                .iter()
                .map(|o| OrderItem {
                    expr: substitute_expr(&o.expr, map),
                    desc: o.desc,
                    nulls_first: o.nulls_first,
                })
                .collect(),
            range: c.range,
        }),
        Expr::Filter {
            agg,
            where_expr,
            range,
        } => Expr::Filter {
            agg: Box::new(substitute_expr(agg, map)),
            where_expr: Box::new(substitute_expr(where_expr, map)),
            range: *range,
        },
        Expr::Case {
            operand,
            whens,
            else_expr,
            range,
        } => Expr::Case {
            operand: operand.as_deref().map(|e| Box::new(substitute_expr(e, map))),
            whens: whens
                .iter()
                .map(|(c, t)| (substitute_expr(c, map), substitute_expr(t, map)))
                .collect(),
            else_expr: else_expr
                .as_deref()
                .map(|e| Box::new(substitute_expr(e, map))),
            range: *range,
        },
        Expr::Subquery { stmt, range } => Expr::Subquery {
            stmt: Box::new(substitute_stmt(stmt, map, &HashMap::new())),
            range: *range,
        },
        Expr::Between {
            expr,
            negated,
            low,
            high,
            range,
        } => Expr::Between {
            expr: Box::new(substitute_expr(expr, map)),
            negated: *negated,
            low: Box::new(substitute_expr(low, map)),
            high: Box::new(substitute_expr(high, map)),
            range: *range,
        },
        Expr::Exists { stmt, range } => Expr::Exists {
            stmt: Box::new(substitute_stmt(stmt, map, &HashMap::new())),
            range: *range,
        },
        Expr::Extract { field, expr, range } => Expr::Extract {
            field: field.clone(),
            expr: Box::new(substitute_expr(expr, map)),
            range: *range,
        },
        Expr::Over {
            expr,
            partition_by,
            order_by,
            frame,
            range,
        } => Expr::Over {
            expr: Box::new(substitute_expr(expr, map)),
            partition_by: partition_by.iter().map(|e| substitute_expr(e, map)).collect(),
            order_by: order_by
                .iter()
                .map(|o| OrderItem {
                    expr: substitute_expr(&o.expr, map),
                    desc: o.desc,
                    nulls_first: o.nulls_first,
                })
                .collect(),
            frame: frame.as_deref().map(|f| substitute_window_frame(f, map)),
            range: *range,
        },
        _ => expr.clone(),
    }
}

fn substitute_window_frame(frame: &str, map: &HashMap<String, Expr>) -> String {
    let tokens = crate::lexer::lex(frame);
    let mut out = String::with_capacity(frame.len());
    for tok in tokens {
        if tok.kind == crate::syntax::SyntaxKind::PARAM {
            let name = tok.text.trim_start_matches('$');
            if let Some(replacement) = map.get(name) {
                out.push_str(&format_expr(replacement));
                continue;
            }
        }
        out.push_str(tok.text);
    }
    out
}

fn substitute_select_item(item: &SelectItem, map: &HashMap<String, Expr>) -> SelectItem {
    match item {
        SelectItem::Expr { expr, alias, range } => SelectItem::Expr {
            expr: substitute_expr(expr, map),
            alias: alias.clone(),
            range: *range,
        },
        other => other.clone(),
    }
}

fn tf_to_expr(tf: &TableFactor) -> Expr {
    match tf {
        TableFactor::Table { name, range, .. } => match name.split_once('.') {
            Some((schema, tbl)) => Expr::Column {
                table: Some(schema.to_string()),
                name: tbl.to_string(),
                range: *range,
            },
            None => Expr::Column {
                table: None,
                name: name.clone(),
                range: *range,
            },
        },
        TableFactor::FnCall { call, .. } => Expr::Call(call.clone()),
        TableFactor::Subquery { stmt, range, .. } => Expr::Subquery {
            stmt: stmt.clone(),
            range: *range,
        },
        TableFactor::Param { name, range, .. } => Expr::Param {
            name: name.clone(),
            range: *range,
        },
    }
}

fn with_table_alias(tf: TableFactor, alias: Option<TableAlias>, fallback_subq_alias: &str) -> TableFactor {
    match tf {
        TableFactor::Table { name, alias: existing, range } => TableFactor::Table {
            name,
            alias: alias.or(existing),
            range,
        },
        TableFactor::FnCall { call, alias: existing, range } => TableFactor::FnCall {
            call,
            alias: alias.or(existing),
            range,
        },
        TableFactor::Subquery { stmt, alias: existing, range } => TableFactor::Subquery {
            stmt,
            alias: alias.or(existing).or_else(|| {
                Some(TableAlias {
                    name: fallback_subq_alias.to_string(),
                    columns: Vec::new(),
                })
            }),
            range,
        },
        TableFactor::Param { name, alias: existing, range } => TableFactor::Param {
            name,
            alias: alias.or(existing),
            range,
        },
    }
}

fn substitute_tf(
    tf: &TableFactor,
    map: &HashMap<String, Expr>,
    table_map: &HashMap<String, TableFactor>,
) -> TableFactor {
    match tf {
        TableFactor::Table { .. } => tf.clone(),
        TableFactor::Param { name, alias, .. } => {
            if let Some(replacement) = table_map.get(name) {
                with_table_alias(replacement.clone(), alias.clone(), name)
            } else {
                tf.clone()
            }
        }
        TableFactor::FnCall { call, alias, range } => TableFactor::FnCall {
            call: CallExpr {
                name: call.name.clone(),
                raw_name: call.raw_name.clone(),
                distinct: call.distinct,
                args: call.args.iter().map(|a| substitute_expr(a, map)).collect(),
                order_by: call
                    .order_by
                    .iter()
                    .map(|o| OrderItem {
                        expr: substitute_expr(&o.expr, map),
                        desc: o.desc,
                        nulls_first: o.nulls_first,
                    })
                    .collect(),
                range: call.range,
            },
            alias: alias.clone(),
            range: *range,
        },
        TableFactor::Subquery { stmt, alias, range } => TableFactor::Subquery {
            stmt: Box::new(substitute_stmt(stmt, map, table_map)),
            alias: alias.clone(),
            range: *range,
        },
    }
}

fn substitute_with(
    w: &WithClause,
    map: &HashMap<String, Expr>,
    table_map: &HashMap<String, TableFactor>,
) -> WithClause {
    WithClause {
        recursive: w.recursive,
        ctes: w
            .ctes
            .iter()
            .map(|c| Cte {
                name: c.name.clone(),
                materialized: c.materialized,
                body: match &c.body {
                    CteBody::Stmt(s) => CteBody::Stmt(Box::new(substitute_stmt(s, map, table_map))),
                    CteBody::Call(call) => CteBody::Call(CallExpr {
                        name: call.name.clone(),
                        raw_name: call.raw_name.clone(),
                        distinct: call.distinct,
                        args: call.args.iter().map(|a| substitute_expr(a, map)).collect(),
                        order_by: call
                            .order_by
                            .iter()
                            .map(|o| OrderItem {
                                expr: substitute_expr(&o.expr, map),
                                desc: o.desc,
                                nulls_first: o.nulls_first,
                            })
                            .collect(),
                        range: call.range,
                    }),
                },
                range: c.range,
            })
            .collect(),
        range: w.range,
    }
}

fn substitute_stmt(
    stmt: &Stmt,
    map: &HashMap<String, Expr>,
    table_map: &HashMap<String, TableFactor>,
) -> Stmt {
    match stmt {
        Stmt::Select(s) => Stmt::Select(SelectStmt {
            with: s.with.as_ref().map(|w| substitute_with(w, map, table_map)),
            distinct: s.distinct,
            distinct_on: s.distinct_on.iter().map(|e| substitute_expr(e, map)).collect(),
            projection: s
                .projection
                .iter()
                .map(|i| substitute_select_item(i, map))
                .collect(),
            from: s
                .from
                .iter()
                .map(|tf| substitute_tf(tf, map, table_map))
                .collect(),
            joins: s
                .joins
                .iter()
                .map(|j| JoinClause {
                    kind: j.kind,
                    table: substitute_tf(&j.table, map, table_map),
                    on: j.on.as_ref().map(|e| substitute_expr(e, map)),
                    range: j.range,
                })
                .collect(),
            selection: s.selection.as_ref().map(|e| substitute_expr(e, map)),
            group_by: s.group_by.iter().map(|e| substitute_expr(e, map)).collect(),
            having: s.having.as_ref().map(|e| substitute_expr(e, map)),
            order_by: s
                .order_by
                .iter()
                .map(|o| OrderItem {
                    expr: substitute_expr(&o.expr, map),
                    desc: o.desc,
                    nulls_first: o.nulls_first,
                })
                .collect(),
            limit: s.limit.as_ref().map(|e| substitute_expr(e, map)),
            offset: s.offset.as_ref().map(|e| substitute_expr(e, map)),
            lock_clause: s.lock_clause.clone(),
            range: s.range,
        }),
        Stmt::SetOp(so) => Stmt::SetOp(SetOpStmt {
            op: so.op,
            all: so.all,
            left: Box::new(substitute_stmt(&so.left, map, table_map)),
            right: Box::new(substitute_stmt(&so.right, map, table_map)),
            order_by: so
                .order_by
                .iter()
                .map(|o| OrderItem {
                    expr: substitute_expr(&o.expr, map),
                    desc: o.desc,
                    nulls_first: o.nulls_first,
                })
                .collect(),
            limit: so.limit.as_ref().map(|e| substitute_expr(e, map)),
            offset: so.offset.as_ref().map(|e| substitute_expr(e, map)),
            lock_clause: so.lock_clause.clone(),
            range: so.range,
        }),
        Stmt::Update(u) => Stmt::Update(UpdateStmt {
            with: u.with.as_ref().map(|w| substitute_with(w, map, table_map)),
            target: substitute_tf(&u.target, map, table_map),
            assignments: u
                .assignments
                .iter()
                .map(|(c, e)| (c.clone(), substitute_expr(e, map)))
                .collect(),
            from: u
                .from
                .iter()
                .map(|tf| substitute_tf(tf, map, table_map))
                .collect(),
            joins: u
                .joins
                .iter()
                .map(|j| JoinClause {
                    kind: j.kind,
                    table: substitute_tf(&j.table, map, table_map),
                    on: j.on.as_ref().map(|e| substitute_expr(e, map)),
                    range: j.range,
                })
                .collect(),
            selection: u.selection.as_ref().map(|e| substitute_expr(e, map)),
            returning: u
                .returning
                .iter()
                .map(|i| substitute_select_item(i, map))
                .collect(),
            range: u.range,
        }),
        Stmt::Delete(d) => Stmt::Delete(DeleteStmt {
            with: d.with.as_ref().map(|w| substitute_with(w, map, table_map)),
            target: substitute_tf(&d.target, map, table_map),
            using: d
                .using
                .iter()
                .map(|tf| substitute_tf(tf, map, table_map))
                .collect(),
            selection: d.selection.as_ref().map(|e| substitute_expr(e, map)),
            returning: d
                .returning
                .iter()
                .map(|i| substitute_select_item(i, map))
                .collect(),
            range: d.range,
        }),
        Stmt::Insert(i) => Stmt::Insert(InsertStmt {
            with: i.with.as_ref().map(|w| substitute_with(w, map, table_map)),
            target: substitute_tf(&i.target, map, table_map),
            columns: i.columns.clone(),
            values: i
                .values
                .iter()
                .map(|row| row.iter().map(|e| substitute_expr(e, map)).collect())
                .collect(),
            query: i
                .query
                .as_deref()
                .map(|q| Box::new(substitute_stmt(q, map, table_map))),
            on_conflict: i.on_conflict.as_ref().map(|oc| OnConflictClause {
                target: oc.target.as_ref().map(|t| match t {
                    ConflictTarget::Columns {
                        columns,
                        where_clause,
                    } => ConflictTarget::Columns {
                        columns: columns.clone(),
                        where_clause: where_clause.as_ref().map(|e| substitute_expr(e, map)),
                    },
                    ConflictTarget::Constraint(c) => ConflictTarget::Constraint(c.clone()),
                }),
                action: match &oc.action {
                    ConflictAction::DoNothing => ConflictAction::DoNothing,
                    ConflictAction::DoUpdate {
                        assignments,
                        selection,
                    } => ConflictAction::DoUpdate {
                        assignments: assignments
                            .iter()
                            .map(|(col, e)| (col.clone(), substitute_expr(e, map)))
                            .collect(),
                        selection: selection.as_ref().map(|e| substitute_expr(e, map)),
                    },
                },
                range: oc.range,
            }),
            returning: i
                .returning
                .iter()
                .map(|it| substitute_select_item(it, map))
                .collect(),
            range: i.range,
        }),
    }
}

fn collect_used_names(stmt: &Stmt, used: &mut HashSet<String>) {
    if let Stmt::SetOp(so) = stmt {
        collect_used_names(&so.left, used);
        collect_used_names(&so.right, used);
        return;
    }
    let with_opt = match stmt {
        Stmt::Select(s) => &s.with,
        Stmt::Update(u) => &u.with,
        Stmt::Delete(d) => &d.with,
        Stmt::Insert(i) => &i.with,
        Stmt::SetOp(_) => unreachable!(),
    };
    if let Some(w) = with_opt {
        for cte in &w.ctes {
            used.insert(cte.name.clone());
            if let CteBody::Stmt(s) = &cte.body {
                collect_used_names(s, used);
            }
        }
    }
    match stmt {
        Stmt::Select(s) => {
            for tf in &s.from {
                collect_used_names_tf(tf, used);
            }
            for j in &s.joins {
                collect_used_names_tf(&j.table, used);
            }
        }
        Stmt::Update(u) => {
            collect_used_names_tf(&u.target, used);
            for tf in &u.from {
                collect_used_names_tf(tf, used);
            }
            for j in &u.joins {
                collect_used_names_tf(&j.table, used);
            }
        }
        Stmt::Delete(d) => {
            collect_used_names_tf(&d.target, used);
            for tf in &d.using {
                collect_used_names_tf(tf, used);
            }
        }
        Stmt::Insert(i) => {
            collect_used_names_tf(&i.target, used);
            if let Some(q) = &i.query {
                collect_used_names(q, used);
            }
        }
        Stmt::SetOp(_) => unreachable!(),
    }
}

fn collect_used_names_tf(tf: &TableFactor, used: &mut HashSet<String>) {
    match tf {
        TableFactor::Table { name, alias, .. } => {
            used.insert(name.clone());
            if let Some(a) = alias {
                used.insert(a.name.clone());
            }
        }
        TableFactor::FnCall { alias, .. } => {
            if let Some(a) = alias {
                used.insert(a.name.clone());
            }
        }
        TableFactor::Subquery { stmt, alias, .. } => {
            if let Some(a) = alias {
                used.insert(a.name.clone());
            }
            collect_used_names(stmt, used);
        }
        TableFactor::Param { alias, .. } => {
            if let Some(a) = alias {
                used.insert(a.name.clone());
            }
        }
    }
}

fn fresh_cte_name(base: &str, used: &mut HashSet<String>) -> String {
    let mut idx = 1usize;
    loop {
        let cand = format!("{base}_{idx}");
        if used.insert(cand.clone()) {
            return cand;
        }
        idx += 1;
    }
}

type CallKey = (PathBuf, String, Vec<String>);

#[derive(Debug, Clone)]
pub struct CompiledEntryPoint {
    pub module_path: PathBuf,
    pub name: String,
    pub kind: DefKind,
    pub doc: Option<String>,
    pub signature: Signature,
    pub stmt: Stmt,
    pub sql: String,
}

pub struct Compiler<'a> {
    project: &'a ResolvedProject,
}

impl<'a> Compiler<'a> {
    pub fn new(project: &'a ResolvedProject) -> Self {
        Self { project }
    }

    pub fn compile_definition(
        &self,
        module_path: &Path,
        name: &str,
    ) -> Result<CompiledEntryPoint, Vec<Diagnostic>> {
        let canonical = module_path
            .canonicalize()
            .unwrap_or_else(|_| module_path.to_path_buf());
        let module = self.project.modules.get(&canonical).ok_or_else(|| {
            vec![Diagnostic::error(
                format!("Unknown module '{}'", canonical.display()),
                TextRange::default(),
            )]
        })?;
        let def = module.get_def(name).ok_or_else(|| {
            vec![Diagnostic::error(
                format!("Unknown definition '{name}'"),
                TextRange::default(),
            )]
        })?;
        if matches!(def.kind, DefKind::Fn | DefKind::Expr) {
            return Err(vec![
                Diagnostic::error(
                    format!(
                        "Cannot compile '{}' directly: only 'query' and 'mut' are entry points",
                        def.name
                    ),
                    def.range,
                )
                .with_path(canonical),
            ]);
        }

        // Step 2: Type-check
        let mut checker = TypeChecker::new(self.project);
        let signature = checker.infer_definition(&canonical, name)?;
        let pg_compat_errs = checker.verify_package_pg_calls();
        if !pg_compat_errs.is_empty() {
            return Err(pg_compat_errs);
        }

        let body = def.body.as_ref().ok_or_else(|| {
            vec![Diagnostic::error(
                format!("Missing body in '{}'", def.name),
                def.range,
            )]
        })?;

        // Bind top-level entry parameters as explicitly cast $1::type .. $n::type
        let mut bind_map = HashMap::new();
        for (idx, param) in def.params.iter().enumerate() {
            bind_map.insert(
                param.name.clone(),
                Expr::Cast {
                    expr: Box::new(Expr::BindParam {
                        index: idx + 1,
                        range: param.range,
                    }),
                    type_sql: normalize_pg_type(&param.type_sql),
                    range: param.range,
                },
            );
        }

        let mut stmt = substitute_stmt(body, &bind_map, &HashMap::new());
        self.rewrite_required_tables_stmt(&mut stmt, &canonical, &HashSet::new());
        normalize_ctes_stmt(&mut stmt);
        self.expand_statement(&mut stmt, &canonical)?;
        flatten_simple_subqueries_stmt(&mut stmt);

        let sql = format_stmt(&stmt, 0);
        Ok(CompiledEntryPoint {
            module_path: canonical,
            name: def.name.clone(),
            kind: def.kind,
            doc: def.doc.clone(),
            signature,
            stmt,
            sql,
        })
    }

    pub fn compile_all(&self) -> Result<Vec<CompiledEntryPoint>, Vec<Diagnostic>> {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for (path, module) in &self.project.modules {
            for def in &module.definitions {
                if matches!(def.kind, DefKind::Query | DefKind::Mut) {
                    match self.compile_definition(path, &def.name) {
                        Ok(compiled) => out.push(compiled),
                        Err(mut diags) => errors.append(&mut diags),
                    }
                }
            }
        }
        if errors.is_empty() {
            Ok(out)
        } else {
            Err(errors)
        }
    }

    fn build_required_table_subquery(
        &self,
        decl: &TableSchema,
        phys_name: &str,
        alias: Option<TableAlias>,
        orig_name: &str,
        range: TextRange,
    ) -> TableFactor {
        let projection: Vec<SelectItem> = decl
            .columns
            .iter()
            .map(|c| SelectItem::Expr {
                expr: Expr::Column {
                    table: None,
                    name: c.name.clone(),
                    range: TextRange::default(),
                },
                alias: None,
                range: TextRange::default(),
            })
            .collect();
        let inner = SelectStmt {
            with: None,
            distinct: false,
            distinct_on: Vec::new(),
            projection,
            from: vec![TableFactor::Table {
                name: phys_name.to_string(),
                alias: None,
                range,
            }],
            joins: Vec::new(),
            selection: None,
            group_by: Vec::new(),
            having: None,
            order_by: Vec::new(),
            limit: None,
            offset: None,
            lock_clause: None,
            range,
        };
        let subq_alias = alias.unwrap_or_else(|| TableAlias {
            name: table_default_alias(orig_name).to_string(),
            columns: Vec::new(),
        });
        TableFactor::Subquery {
            stmt: Box::new(Stmt::Select(inner)),
            alias: Some(subq_alias),
            range,
        }
    }

    fn rewrite_required_tables_tf(
        &self,
        tf: &mut TableFactor,
        module_path: &Path,
        shadowed: &HashSet<String>,
        qual_rewrites: &mut HashMap<String, String>,
    ) {
        match tf {
            TableFactor::Table { name, alias, range } => {
                if !shadowed.contains(name.as_str()) {
                    if let Ok(TableLookup::Required {
                        decl,
                        bound_physical,
                        ..
                    }) = self.project.lookup_table(module_path, name)
                    {
                        let phys = bound_physical.unwrap_or(&decl.name);
                        if alias.is_none() && name.contains('.') {
                            qual_rewrites
                                .insert(name.clone(), table_default_alias(name).to_string());
                        }
                        *tf = self.build_required_table_subquery(
                            decl,
                            phys,
                            alias.clone(),
                            name,
                            *range,
                        );
                    }
                }
            }
            TableFactor::Subquery { stmt, .. } => {
                self.rewrite_required_tables_stmt(stmt, module_path, shadowed);
            }
            TableFactor::FnCall { call, .. } => {
                let empty = HashMap::new();
                for arg in &mut call.args {
                    self.rewrite_required_tables_expr(arg, module_path, shadowed, &empty);
                }
            }
            TableFactor::Param { .. } => {}
        }
    }

    fn rewrite_required_tables_dml_target(
        &self,
        tf: &mut TableFactor,
        module_path: &Path,
        shadowed: &HashSet<String>,
        qual_rewrites: &mut HashMap<String, String>,
    ) {
        if let TableFactor::Table { name, alias, .. } = tf {
            if !shadowed.contains(name.as_str()) {
                if let Ok(TableLookup::Required {
                    decl,
                    bound_physical,
                    ..
                }) = self.project.lookup_table(module_path, name)
                {
                    let phys = bound_physical.unwrap_or(&decl.name);
                    if alias.is_none() && name != phys {
                        qual_rewrites.insert(name.clone(), table_default_alias(phys).to_string());
                        let old_bare = table_default_alias(name);
                        let new_bare = table_default_alias(phys);
                        if old_bare != new_bare {
                            qual_rewrites.insert(old_bare.to_string(), new_bare.to_string());
                        }
                    }
                    *name = phys.to_string();
                }
            }
        }
    }

    fn rewrite_required_tables_stmt(
        &self,
        stmt: &mut Stmt,
        module_path: &Path,
        shadowed: &HashSet<String>,
    ) {
        let own_ctes = stmt_cte_names(stmt);
        let next_shadowed: HashSet<String> = shadowed.union(&own_ctes).cloned().collect();

        if let Stmt::SetOp(so) = stmt {
            self.rewrite_required_tables_stmt(&mut so.left, module_path, shadowed);
            self.rewrite_required_tables_stmt(&mut so.right, module_path, shadowed);
            let empty = HashMap::new();
            for o in &mut so.order_by {
                self.rewrite_required_tables_expr(&mut o.expr, module_path, shadowed, &empty);
            }
            if let Some(e) = &mut so.limit {
                self.rewrite_required_tables_expr(e, module_path, shadowed, &empty);
            }
            if let Some(e) = &mut so.offset {
                self.rewrite_required_tables_expr(e, module_path, shadowed, &empty);
            }
            return;
        }

        let with_opt = match stmt {
            Stmt::Select(s) => &mut s.with,
            Stmt::Update(u) => &mut u.with,
            Stmt::Delete(d) => &mut d.with,
            Stmt::Insert(i) => &mut i.with,
            Stmt::SetOp(_) => unreachable!(),
        };
        if let Some(w) = with_opt {
            let mut cte_shadowed = shadowed.clone();
            for cte in &mut w.ctes {
                match &mut cte.body {
                    CteBody::Stmt(inner) => {
                        self.rewrite_required_tables_stmt(inner, module_path, &cte_shadowed);
                    }
                    CteBody::Call(call) => {
                        let empty = HashMap::new();
                        for arg in &mut call.args {
                            self.rewrite_required_tables_expr(
                                arg,
                                module_path,
                                &cte_shadowed,
                                &empty,
                            );
                        }
                    }
                }
                cte_shadowed.insert(cte.name.clone());
            }
        }

        let mut qual_rewrites: HashMap<String, String> = HashMap::new();
        match stmt {
            Stmt::Select(s) => {
                for tf in &mut s.from {
                    self.rewrite_required_tables_tf(
                        tf,
                        module_path,
                        &next_shadowed,
                        &mut qual_rewrites,
                    );
                }
                for j in &mut s.joins {
                    self.rewrite_required_tables_tf(
                        &mut j.table,
                        module_path,
                        &next_shadowed,
                        &mut qual_rewrites,
                    );
                }
                for j in &mut s.joins {
                    if let Some(on) = &mut j.on {
                        self.rewrite_required_tables_expr(
                            on,
                            module_path,
                            &next_shadowed,
                            &qual_rewrites,
                        );
                    }
                }
                for e in &mut s.distinct_on {
                    self.rewrite_required_tables_expr(
                        e,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                for item in &mut s.projection {
                    match item {
                        SelectItem::QualifiedStar { table, .. } => {
                            if let Some(new_q) = qual_rewrites.get(table.as_str()) {
                                *table = new_q.clone();
                            }
                        }
                        SelectItem::Expr { expr, .. } => {
                            self.rewrite_required_tables_expr(
                                expr,
                                module_path,
                                &next_shadowed,
                                &qual_rewrites,
                            );
                        }
                        SelectItem::Star { .. } => {}
                    }
                }
                if let Some(sel) = &mut s.selection {
                    self.rewrite_required_tables_expr(
                        sel,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                for g in &mut s.group_by {
                    self.rewrite_required_tables_expr(
                        g,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                if let Some(h) = &mut s.having {
                    self.rewrite_required_tables_expr(
                        h,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                for o in &mut s.order_by {
                    self.rewrite_required_tables_expr(
                        &mut o.expr,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                if let Some(e) = &mut s.limit {
                    self.rewrite_required_tables_expr(
                        e,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                if let Some(e) = &mut s.offset {
                    self.rewrite_required_tables_expr(
                        e,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
            }
            Stmt::Update(u) => {
                self.rewrite_required_tables_dml_target(
                    &mut u.target,
                    module_path,
                    &next_shadowed,
                    &mut qual_rewrites,
                );
                for tf in &mut u.from {
                    self.rewrite_required_tables_tf(
                        tf,
                        module_path,
                        &next_shadowed,
                        &mut qual_rewrites,
                    );
                }
                for j in &mut u.joins {
                    self.rewrite_required_tables_tf(
                        &mut j.table,
                        module_path,
                        &next_shadowed,
                        &mut qual_rewrites,
                    );
                }
                for j in &mut u.joins {
                    if let Some(on) = &mut j.on {
                        self.rewrite_required_tables_expr(
                            on,
                            module_path,
                            &next_shadowed,
                            &qual_rewrites,
                        );
                    }
                }
                for (_, val) in &mut u.assignments {
                    self.rewrite_required_tables_expr(
                        val,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                if let Some(sel) = &mut u.selection {
                    self.rewrite_required_tables_expr(
                        sel,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                for item in &mut u.returning {
                    match item {
                        SelectItem::QualifiedStar { table, .. } => {
                            if let Some(new_q) = qual_rewrites.get(table.as_str()) {
                                *table = new_q.clone();
                            }
                        }
                        SelectItem::Expr { expr, .. } => {
                            self.rewrite_required_tables_expr(
                                expr,
                                module_path,
                                &next_shadowed,
                                &qual_rewrites,
                            );
                        }
                        SelectItem::Star { .. } => {}
                    }
                }
            }
            Stmt::Delete(d) => {
                self.rewrite_required_tables_dml_target(
                    &mut d.target,
                    module_path,
                    &next_shadowed,
                    &mut qual_rewrites,
                );
                for tf in &mut d.using {
                    self.rewrite_required_tables_tf(
                        tf,
                        module_path,
                        &next_shadowed,
                        &mut qual_rewrites,
                    );
                }
                if let Some(sel) = &mut d.selection {
                    self.rewrite_required_tables_expr(
                        sel,
                        module_path,
                        &next_shadowed,
                        &qual_rewrites,
                    );
                }
                for item in &mut d.returning {
                    match item {
                        SelectItem::QualifiedStar { table, .. } => {
                            if let Some(new_q) = qual_rewrites.get(table.as_str()) {
                                *table = new_q.clone();
                            }
                        }
                        SelectItem::Expr { expr, .. } => {
                            self.rewrite_required_tables_expr(
                                expr,
                                module_path,
                                &next_shadowed,
                                &qual_rewrites,
                            );
                        }
                        SelectItem::Star { .. } => {}
                    }
                }
            }
            Stmt::Insert(i) => {
                self.rewrite_required_tables_dml_target(
                    &mut i.target,
                    module_path,
                    &next_shadowed,
                    &mut qual_rewrites,
                );
                for row in &mut i.values {
                    for e in row {
                        self.rewrite_required_tables_expr(
                            e,
                            module_path,
                            &next_shadowed,
                            &qual_rewrites,
                        );
                    }
                }
                if let Some(q) = &mut i.query {
                    self.rewrite_required_tables_stmt(q, module_path, &next_shadowed);
                }
                if let Some(oc) = &mut i.on_conflict {
                    if let Some(ConflictTarget::Columns {
                        where_clause: Some(w),
                        ..
                    }) = &mut oc.target
                    {
                        self.rewrite_required_tables_expr(
                            w,
                            module_path,
                            &next_shadowed,
                            &qual_rewrites,
                        );
                    }
                    if let ConflictAction::DoUpdate {
                        assignments,
                        selection,
                    } = &mut oc.action
                    {
                        for (_, rhs) in assignments {
                            self.rewrite_required_tables_expr(
                                rhs,
                                module_path,
                                &next_shadowed,
                                &qual_rewrites,
                            );
                        }
                        if let Some(sel) = selection {
                            self.rewrite_required_tables_expr(
                                sel,
                                module_path,
                                &next_shadowed,
                                &qual_rewrites,
                            );
                        }
                    }
                }
                for item in &mut i.returning {
                    match item {
                        SelectItem::QualifiedStar { table, .. } => {
                            if let Some(new_q) = qual_rewrites.get(table.as_str()) {
                                *table = new_q.clone();
                            }
                        }
                        SelectItem::Expr { expr, .. } => {
                            self.rewrite_required_tables_expr(
                                expr,
                                module_path,
                                &next_shadowed,
                                &qual_rewrites,
                            );
                        }
                        SelectItem::Star { .. } => {}
                    }
                }
            }
            Stmt::SetOp(_) => unreachable!(),
        }
    }

    fn rewrite_required_tables_expr(
        &self,
        expr: &mut Expr,
        module_path: &Path,
        shadowed: &HashSet<String>,
        qual_rewrites: &HashMap<String, String>,
    ) {
        match expr {
            Expr::Column {
                table: Some(t), ..
            } => {
                if let Some(new_q) = qual_rewrites.get(t.as_str()) {
                    *t = new_q.clone();
                }
            }
            Expr::Call(c) => {
                for arg in &mut c.args {
                    self.rewrite_required_tables_expr(arg, module_path, shadowed, qual_rewrites);
                }
                for oi in &mut c.order_by {
                    self.rewrite_required_tables_expr(
                        &mut oi.expr,
                        module_path,
                        shadowed,
                        qual_rewrites,
                    );
                }
            }
            Expr::Paren { inner, .. }
            | Expr::Unary { expr: inner, .. }
            | Expr::Cast { expr: inner, .. }
            | Expr::IsNull { expr: inner, .. }
            | Expr::Extract { expr: inner, .. } => {
                self.rewrite_required_tables_expr(inner, module_path, shadowed, qual_rewrites);
            }
            Expr::Binary { left, right, .. } => {
                self.rewrite_required_tables_expr(left, module_path, shadowed, qual_rewrites);
                self.rewrite_required_tables_expr(right, module_path, shadowed, qual_rewrites);
            }
            Expr::InList {
                expr: inner, list, ..
            } => {
                self.rewrite_required_tables_expr(inner, module_path, shadowed, qual_rewrites);
                for item in list {
                    self.rewrite_required_tables_expr(item, module_path, shadowed, qual_rewrites);
                }
            }
            Expr::Between {
                expr: inner,
                low,
                high,
                ..
            } => {
                self.rewrite_required_tables_expr(inner, module_path, shadowed, qual_rewrites);
                self.rewrite_required_tables_expr(low, module_path, shadowed, qual_rewrites);
                self.rewrite_required_tables_expr(high, module_path, shadowed, qual_rewrites);
            }
            Expr::Filter {
                agg, where_expr, ..
            } => {
                self.rewrite_required_tables_expr(agg, module_path, shadowed, qual_rewrites);
                self.rewrite_required_tables_expr(where_expr, module_path, shadowed, qual_rewrites);
            }
            Expr::Over {
                expr: inner,
                partition_by,
                order_by,
                ..
            } => {
                self.rewrite_required_tables_expr(inner, module_path, shadowed, qual_rewrites);
                for p in partition_by {
                    self.rewrite_required_tables_expr(p, module_path, shadowed, qual_rewrites);
                }
                for o in order_by {
                    self.rewrite_required_tables_expr(
                        &mut o.expr,
                        module_path,
                        shadowed,
                        qual_rewrites,
                    );
                }
            }
            Expr::Case {
                operand,
                whens,
                else_expr,
                ..
            } => {
                if let Some(op) = operand {
                    self.rewrite_required_tables_expr(op, module_path, shadowed, qual_rewrites);
                }
                for (c, t) in whens {
                    self.rewrite_required_tables_expr(c, module_path, shadowed, qual_rewrites);
                    self.rewrite_required_tables_expr(t, module_path, shadowed, qual_rewrites);
                }
                if let Some(el) = else_expr {
                    self.rewrite_required_tables_expr(el, module_path, shadowed, qual_rewrites);
                }
            }
            Expr::Subquery { stmt, .. } | Expr::Exists { stmt, .. } => {
                self.rewrite_required_tables_stmt(stmt, module_path, shadowed);
                if !qual_rewrites.is_empty() {
                    rewrite_outer_qualifiers_stmt(stmt, qual_rewrites);
                }
            }
            _ => {}
        }
    }

    fn expand_relation_arg(
        &self,
        arg: &Expr,
        caller_module_path: &Path,
        param_name: &str,
    ) -> Result<TableFactor, Vec<Diagnostic>> {
        match arg {
            Expr::Column {
                table: None,
                name,
                range,
            } => {
                if let Ok(TableLookup::Required {
                    decl,
                    bound_physical,
                    ..
                }) = self.project.lookup_table(caller_module_path, name)
                {
                    let phys = bound_physical.unwrap_or(&decl.name);
                    return Ok(self.build_required_table_subquery(decl, phys, None, name, *range));
                }
                Ok(TableFactor::Table {
                    name: name.clone(),
                    alias: None,
                    range: *range,
                })
            }
            Expr::Column {
                table: Some(schema),
                name,
                range,
            } => {
                let full_name = format!("{schema}.{name}");
                if let Ok(TableLookup::Required {
                    decl,
                    bound_physical,
                    ..
                }) = self.project.lookup_table(caller_module_path, &full_name)
                {
                    let phys = bound_physical.unwrap_or(&decl.name);
                    return Ok(self.build_required_table_subquery(
                        decl,
                        phys,
                        None,
                        &full_name,
                        *range,
                    ));
                }
                Ok(TableFactor::Table {
                    name: full_name,
                    alias: None,
                    range: *range,
                })
            }
            Expr::Call(call) => {
                if let Some((target_path, fn_def)) =
                    self.project.get_fn(caller_module_path, &call.name)
                {
                    let expanded =
                        self.expand_fn_body(target_path, fn_def, &call.args, caller_module_path)?;
                    Ok(TableFactor::Subquery {
                        stmt: Box::new(expanded),
                        alias: Some(TableAlias {
                            name: fn_def.name.clone(),
                            columns: Vec::new(),
                        }),
                        range: call.range,
                    })
                } else {
                    Ok(TableFactor::FnCall {
                        call: call.clone(),
                        alias: None,
                        range: call.range,
                    })
                }
            }
            Expr::Subquery { stmt, range } => {
                let mut inner = (**stmt).clone();
                normalize_ctes_stmt(&mut inner);
                self.expand_statement(&mut inner, caller_module_path)?;
                Ok(TableFactor::Subquery {
                    stmt: Box::new(inner),
                    alias: Some(TableAlias {
                        name: param_name.to_string(),
                        columns: Vec::new(),
                    }),
                    range: *range,
                })
            }
            Expr::Param { name, range } => Ok(TableFactor::Param {
                name: name.clone(),
                alias: None,
                range: *range,
            }),
            _ => Err(vec![Diagnostic::error(
                format!(
                    "Expected a table, CTE, or fn call for table parameter '${param_name}'"
                ),
                arg.range(),
            )]),
        }
    }

    fn expand_fn_body(
        &self,
        target_path: &Path,
        fn_def: &Definition,
        args: &[Expr],
        caller_module_path: &Path,
    ) -> Result<Stmt, Vec<Diagnostic>> {
        let mut scalar_map = HashMap::new();
        let mut table_map = HashMap::new();
        for (param, arg) in fn_def.params.iter().zip(args.iter()) {
            if param.is_table() {
                let expanded_tf =
                    self.expand_relation_arg(arg, caller_module_path, &param.name)?;
                scalar_map.insert(param.name.clone(), tf_to_expr(&expanded_tf));
                table_map.insert(param.name.clone(), expanded_tf);
            } else {
                let mut coerced = coerce_arg(arg, param);
                self.expand_expr_in_place(&mut coerced, caller_module_path)?;
                scalar_map.insert(param.name.clone(), coerced);
            }
        }
        let mut body_rewritten = fn_def
            .body
            .as_ref()
            .ok_or_else(|| {
                vec![Diagnostic::error(
                    format!("Missing body in fn '{}'", fn_def.name),
                    fn_def.range,
                )]
            })?
            .clone();
        self.rewrite_required_tables_stmt(&mut body_rewritten, target_path, &HashSet::new());
        let mut substituted = substitute_stmt(&body_rewritten, &scalar_map, &table_map);
        normalize_ctes_stmt(&mut substituted);
        self.expand_statement(&mut substituted, target_path)?;
        Ok(substituted)
    }

    fn expand_statement(
        &self,
        stmt: &mut Stmt,
        module_path: &Path,
    ) -> Result<(), Vec<Diagnostic>> {
        let top_ctes = stmt_cte_names(stmt);

        // 1. Count occurrences of each eligible table-position call across this statement
        let mut counts: BTreeMap<CallKey, usize> = BTreeMap::new();
        let mut first_args: HashMap<CallKey, Vec<Expr>> = HashMap::new();
        self.count_calls_stmt(
            stmt,
            module_path,
            &HashSet::new(),
            true,
            &mut counts,
            &mut first_args,
        )?;

        // 2. Lift any eligible call with count >= 2 into a CTE (applying the lift rule)
        let mut used: HashSet<String> = HashSet::new();
        for tbl_name in self.project.schema.tables.keys() {
            used.insert(tbl_name.clone());
            used.insert(table_default_alias(tbl_name).to_string());
        }
        collect_used_names(stmt, &mut used);

        let mut lifted_before: Vec<Cte> = Vec::new();
        let mut lifted_after: Vec<Cte> = Vec::new();
        let mut lifted_map: HashMap<CallKey, String> = HashMap::new();

        for (key, count) in counts {
            if count < 2 {
                continue;
            }
            let (ref target_path, ref fn_name, _) = key;
            let fn_def = self
                .project
                .modules
                .get(target_path)
                .and_then(|m| m.get_def(fn_name))
                .expect("resolved fn must exist");
            let args = &first_args[&key];
            let depends_on_top_cte =
                table_arg_references_any(args, &fn_def.params, &top_ctes);
            let expanded = self.expand_fn_body(target_path, fn_def, args, module_path)?;
            // Lift rule: if lifted body contains a materialized CTE, emit lifted CTE as materialized
            let is_mat = contains_materialized_cte(&expanded);
            let cte_name = fresh_cte_name(fn_name, &mut used);
            let cte = Cte {
                name: cte_name.clone(),
                materialized: Some(is_mat),
                body: CteBody::Stmt(Box::new(expanded)),
                range: TextRange::default(),
            };
            if depends_on_top_cte {
                lifted_after.push(cte);
            } else {
                lifted_before.push(cte);
            }
            lifted_map.insert(key, cte_name);
        }

        // 3. Rewrite bare WITH calls and table-position calls
        self.rewrite_stmt(stmt, module_path, &lifted_map, &HashSet::new(), true)?;

        // 4. Attach lifted CTEs to statement's WITH clause (respecting CTE dependencies)
        if !lifted_before.is_empty() || !lifted_after.is_empty() {
            fn leftmost_with_mut(stmt: &mut Stmt) -> &mut Option<WithClause> {
                match stmt {
                    Stmt::Select(s) => &mut s.with,
                    Stmt::SetOp(so) => leftmost_with_mut(&mut so.left),
                    Stmt::Update(u) => &mut u.with,
                    Stmt::Delete(d) => &mut d.with,
                    Stmt::Insert(i) => &mut i.with,
                }
            }
            let with_slot = leftmost_with_mut(stmt);
            if let Some(existing) = with_slot {
                let mut combined = lifted_before;
                combined.append(&mut existing.ctes);
                combined.append(&mut lifted_after);
                existing.ctes = combined;
            } else {
                let mut combined = lifted_before;
                combined.append(&mut lifted_after);
                *with_slot = Some(WithClause {
                    recursive: false,
                    ctes: combined,
                    range: TextRange::default(),
                });
            }
        }

        Ok(())
    }

    fn call_key(
        &self,
        call: &CallExpr,
        module_path: &Path,
    ) -> Result<Option<(CallKey, &PathBuf, &Definition)>, Vec<Diagnostic>> {
        let Some((target_path, fn_def)) = self.project.get_fn(module_path, &call.name) else {
            if self.project.get_extern(module_path, &call.name).is_some()
                || is_postgres_srf(&call.name)
            {
                return Ok(None);
            }
            return Err(vec![Diagnostic::error(
                format!("Unknown function '{}'", call.name),
                call.range,
            )]);
        };

        for (arg, param) in call.args.iter().zip(fn_def.params.iter()) {
            if !param.is_table() && has_column_ref(arg) {
                return Err(vec![Diagnostic::error(
                    format!(
                        "Outer-scope column references in arguments to '{}' are not supported in v1",
                        fn_def.name
                    ),
                    arg.range(),
                )]);
            }
        }

        let mut visiting = HashSet::new();
        if call
            .args
            .iter()
            .any(|a| is_volatile_expr_in(a, self.project, module_path, &mut visiting))
        {
            return Ok(None);
        }
        if fn_def
            .body
            .as_ref()
            .is_some_and(|s| is_volatile_stmt_in(s, self.project, target_path, &mut visiting))
        {
            return Ok(None);
        }

        let norm_args = call
            .args
            .iter()
            .zip(fn_def.params.iter())
            .map(|(a, p)| {
                if p.is_table() {
                    if let Expr::Column { table, name, .. } = a {
                        let full_name = match table {
                            Some(s) => format!("{s}.{name}"),
                            None => name.clone(),
                        };
                        if let Ok(TableLookup::Required {
                            decl,
                            bound_physical,
                            ..
                        }) = self.project.lookup_table(module_path, &full_name)
                        {
                            let phys = bound_physical.unwrap_or(&decl.name);
                            let cols = decl
                                .columns
                                .iter()
                                .map(|c| c.name.as_str())
                                .collect::<Vec<_>>()
                                .join(",");
                            return format!("__req({phys}:{cols})");
                        }
                    }
                    format_expr(a)
                } else {
                    format_expr(&coerce_arg(a, p))
                }
            })
            .collect();

        Ok(Some((
            (target_path.clone(), fn_def.name.clone(), norm_args),
            target_path,
            fn_def,
        )))
    }

    fn count_calls_stmt(
        &self,
        stmt: &Stmt,
        module_path: &Path,
        shadowed: &HashSet<String>,
        is_root: bool,
        counts: &mut BTreeMap<CallKey, usize>,
        first_args: &mut HashMap<CallKey, Vec<Expr>>,
    ) -> Result<(), Vec<Diagnostic>> {
        let own_ctes = stmt_cte_names(stmt);
        let body_shadowed: HashSet<String> = if is_root {
            shadowed.clone()
        } else {
            shadowed.union(&own_ctes).cloned().collect()
        };
        let cte_shadowed: HashSet<String> = shadowed.union(&own_ctes).cloned().collect();

        match stmt {
            Stmt::Select(s) => {
                if let Some(w) = &s.with {
                    for cte in &w.ctes {
                        if let CteBody::Stmt(inner) = &cte.body {
                            self.count_calls_stmt(
                                inner,
                                module_path,
                                &cte_shadowed,
                                false,
                                counts,
                                first_args,
                            )?;
                        }
                    }
                }
                for tf in &s.from {
                    self.count_calls_tf(tf, module_path, &body_shadowed, counts, first_args)?;
                }
                for j in &s.joins {
                    self.count_calls_tf(&j.table, module_path, &body_shadowed, counts, first_args)?;
                }
            }
            Stmt::SetOp(so) => {
                self.count_calls_stmt(
                    &so.left,
                    module_path,
                    &body_shadowed,
                    is_root,
                    counts,
                    first_args,
                )?;
                self.count_calls_stmt(
                    &so.right,
                    module_path,
                    &body_shadowed,
                    is_root,
                    counts,
                    first_args,
                )?;
            }
            Stmt::Update(u) => {
                for tf in &u.from {
                    self.count_calls_tf(tf, module_path, &body_shadowed, counts, first_args)?;
                }
                for j in &u.joins {
                    self.count_calls_tf(&j.table, module_path, &body_shadowed, counts, first_args)?;
                }
            }
            Stmt::Delete(d) => {
                for tf in &d.using {
                    self.count_calls_tf(tf, module_path, &body_shadowed, counts, first_args)?;
                }
            }
            Stmt::Insert(i) => {
                if let Some(q) = &i.query {
                    self.count_calls_stmt(
                        q,
                        module_path,
                        &body_shadowed,
                        false,
                        counts,
                        first_args,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn count_calls_tf(
        &self,
        tf: &TableFactor,
        module_path: &Path,
        shadowed: &HashSet<String>,
        counts: &mut BTreeMap<CallKey, usize>,
        first_args: &mut HashMap<CallKey, Vec<Expr>>,
    ) -> Result<(), Vec<Diagnostic>> {
        match tf {
            TableFactor::FnCall { call, .. } => {
                if let Some((key, _, fn_def)) = self.call_key(call, module_path)? {
                    if !table_arg_references_any(&call.args, &fn_def.params, shadowed) {
                        *counts.entry(key.clone()).or_insert(0) += 1;
                        first_args.entry(key).or_insert_with(|| call.args.clone());
                    }
                }
            }
            TableFactor::Subquery { stmt, .. } => {
                self.count_calls_stmt(stmt, module_path, shadowed, false, counts, first_args)?;
            }
            TableFactor::Table { .. } | TableFactor::Param { .. } => {}
        }
        Ok(())
    }

    fn rewrite_stmt(
        &self,
        stmt: &mut Stmt,
        module_path: &Path,
        lifted_map: &HashMap<CallKey, String>,
        shadowed: &HashSet<String>,
        is_root: bool,
    ) -> Result<(), Vec<Diagnostic>> {
        let own_ctes = stmt_cte_names(stmt);
        let body_shadowed: HashSet<String> = if is_root {
            shadowed.clone()
        } else {
            shadowed.union(&own_ctes).cloned().collect()
        };
        let cte_shadowed: HashSet<String> = shadowed.union(&own_ctes).cloned().collect();

        if let Stmt::SetOp(so) = stmt {
            self.rewrite_stmt(&mut so.left, module_path, lifted_map, &body_shadowed, is_root)?;
            self.rewrite_stmt(&mut so.right, module_path, lifted_map, &body_shadowed, is_root)?;
            for o in &mut so.order_by {
                self.expand_expr_in_place(&mut o.expr, module_path)?;
            }
            if let Some(e) = &mut so.limit {
                self.expand_expr_in_place(e, module_path)?;
            }
            if let Some(e) = &mut so.offset {
                self.expand_expr_in_place(e, module_path)?;
            }
            return Ok(());
        }
        let with_opt = match stmt {
            Stmt::Select(s) => &mut s.with,
            Stmt::Update(u) => &mut u.with,
            Stmt::Delete(d) => &mut d.with,
            Stmt::Insert(i) => &mut i.with,
            Stmt::SetOp(_) => unreachable!(),
        };
        if let Some(w) = with_opt {
            for cte in &mut w.ctes {
                match &mut cte.body {
                    CteBody::Call(call) => {
                        if let Some((target_path, fn_def)) =
                            self.project.get_fn(module_path, &call.name)
                        {
                            let expanded = self.expand_fn_body(
                                target_path,
                                fn_def,
                                &call.args,
                                module_path,
                            )?;
                            cte.body = CteBody::Stmt(Box::new(expanded));
                        }
                    }
                    CteBody::Stmt(inner) => {
                        self.rewrite_stmt(inner, module_path, lifted_map, &cte_shadowed, false)?;
                    }
                }
            }
        }

        match stmt {
            Stmt::Select(s) => {
                for tf in &mut s.from {
                    self.rewrite_tf(tf, module_path, lifted_map, &body_shadowed)?;
                }
                for j in &mut s.joins {
                    self.rewrite_tf(&mut j.table, module_path, lifted_map, &body_shadowed)?;
                    if let Some(on) = &mut j.on {
                        self.expand_expr_in_place(on, module_path)?;
                    }
                }
                for e in &mut s.distinct_on {
                    self.expand_expr_in_place(e, module_path)?;
                }
                for item in &mut s.projection {
                    if let SelectItem::Expr { expr, .. } = item {
                        self.expand_expr_in_place(expr, module_path)?;
                    }
                }
                if let Some(sel) = &mut s.selection {
                    self.expand_expr_in_place(sel, module_path)?;
                }
                for g in &mut s.group_by {
                    self.expand_expr_in_place(g, module_path)?;
                }
                if let Some(h) = &mut s.having {
                    self.expand_expr_in_place(h, module_path)?;
                }
                for o in &mut s.order_by {
                    self.expand_expr_in_place(&mut o.expr, module_path)?;
                }
                if let Some(e) = &mut s.limit {
                    self.expand_expr_in_place(e, module_path)?;
                }
                if let Some(e) = &mut s.offset {
                    self.expand_expr_in_place(e, module_path)?;
                }
            }
            Stmt::Update(u) => {
                for tf in &mut u.from {
                    self.rewrite_tf(tf, module_path, lifted_map, &body_shadowed)?;
                }
                for j in &mut u.joins {
                    self.rewrite_tf(&mut j.table, module_path, lifted_map, &body_shadowed)?;
                    if let Some(on) = &mut j.on {
                        self.expand_expr_in_place(on, module_path)?;
                    }
                }
                for (_, val) in &mut u.assignments {
                    self.expand_expr_in_place(val, module_path)?;
                }
                if let Some(sel) = &mut u.selection {
                    self.expand_expr_in_place(sel, module_path)?;
                }
                for item in &mut u.returning {
                    if let SelectItem::Expr { expr, .. } = item {
                        self.expand_expr_in_place(expr, module_path)?;
                    }
                }
            }
            Stmt::Delete(d) => {
                for tf in &mut d.using {
                    self.rewrite_tf(tf, module_path, lifted_map, &body_shadowed)?;
                }
                if let Some(sel) = &mut d.selection {
                    self.expand_expr_in_place(sel, module_path)?;
                }
                for item in &mut d.returning {
                    if let SelectItem::Expr { expr, .. } = item {
                        self.expand_expr_in_place(expr, module_path)?;
                    }
                }
            }
            Stmt::Insert(i) => {
                for row in &mut i.values {
                    for e in row {
                        self.expand_expr_in_place(e, module_path)?;
                    }
                }
                if let Some(q) = &mut i.query {
                    self.rewrite_stmt(q, module_path, lifted_map, &body_shadowed, false)?;
                }
                if let Some(oc) = &mut i.on_conflict {
                    if let Some(ConflictTarget::Columns {
                        where_clause: Some(wc),
                        ..
                    }) = &mut oc.target
                    {
                        self.expand_expr_in_place(wc, module_path)?;
                    }
                    if let ConflictAction::DoUpdate {
                        assignments,
                        selection,
                    } = &mut oc.action
                    {
                        for (_, e) in assignments {
                            self.expand_expr_in_place(e, module_path)?;
                        }
                        if let Some(sel) = selection {
                            self.expand_expr_in_place(sel, module_path)?;
                        }
                    }
                }
                for item in &mut i.returning {
                    if let SelectItem::Expr { expr, .. } = item {
                        self.expand_expr_in_place(expr, module_path)?;
                    }
                }
            }
            Stmt::SetOp(_) => unreachable!(),
        }
        Ok(())
    }

    fn expand_expr_in_place(
        &self,
        expr: &mut Expr,
        module_path: &Path,
    ) -> Result<(), Vec<Diagnostic>> {
        match expr {
            Expr::Call(call) => {
                for arg in &mut call.args {
                    self.expand_expr_in_place(arg, module_path)?;
                }
                for oi in &mut call.order_by {
                    self.expand_expr_in_place(&mut oi.expr, module_path)?;
                }
                if let Some((target_path, def)) = self.project.get_fn(module_path, &call.name) {
                    if def.kind == DefKind::Expr {
                        let body = def.expr_body.as_ref().ok_or_else(|| {
                            vec![Diagnostic::error(
                                format!("Missing body in expr '{}'", def.name),
                                def.range,
                            )]
                        })?;
                        let mut scalar_map = HashMap::new();
                        for (param, arg) in def.params.iter().zip(call.args.iter()) {
                            scalar_map.insert(param.name.clone(), coerce_arg(arg, param));
                        }
                        let mut inlined = substitute_expr(body, &scalar_map);
                        self.rewrite_required_tables_expr(
                            &mut inlined,
                            target_path,
                            &HashSet::new(),
                            &HashMap::new(),
                        );
                        self.expand_expr_in_place(&mut inlined, target_path)?;
                        if matches!(
                            inlined,
                            Expr::Binary { .. }
                                | Expr::Unary { .. }
                                | Expr::IsNull { .. }
                                | Expr::Between { .. }
                                | Expr::InList { .. }
                        ) {
                            let r = inlined.range();
                            inlined = Expr::Paren {
                                inner: Box::new(inlined),
                                range: r,
                            };
                        }
                        *expr = inlined;
                    }
                } else if let Some(orig) = self
                    .project
                    .get_extern_original_name(module_path, &call.name)
                {
                    if orig != call.name {
                        call.name = orig.to_string();
                        call.raw_name = sql_ident(orig);
                    }
                }
            }
            Expr::Paren { inner, .. }
            | Expr::Unary { expr: inner, .. }
            | Expr::Cast { expr: inner, .. }
            | Expr::IsNull { expr: inner, .. }
            | Expr::Extract { expr: inner, .. } => {
                self.expand_expr_in_place(inner, module_path)?;
            }
            Expr::Binary { left, right, .. } => {
                self.expand_expr_in_place(left, module_path)?;
                self.expand_expr_in_place(right, module_path)?;
            }
            Expr::InList {
                expr: inner, list, ..
            } => {
                self.expand_expr_in_place(inner, module_path)?;
                for item in list {
                    self.expand_expr_in_place(item, module_path)?;
                }
            }
            Expr::Between {
                expr: inner,
                low,
                high,
                ..
            } => {
                self.expand_expr_in_place(inner, module_path)?;
                self.expand_expr_in_place(low, module_path)?;
                self.expand_expr_in_place(high, module_path)?;
            }
            Expr::Filter {
                agg, where_expr, ..
            } => {
                self.expand_expr_in_place(agg, module_path)?;
                self.expand_expr_in_place(where_expr, module_path)?;
            }
            Expr::Over {
                expr: inner,
                partition_by,
                order_by,
                ..
            } => {
                self.expand_expr_in_place(inner, module_path)?;
                for p in partition_by {
                    self.expand_expr_in_place(p, module_path)?;
                }
                for o in order_by {
                    self.expand_expr_in_place(&mut o.expr, module_path)?;
                }
            }
            Expr::Case {
                operand,
                whens,
                else_expr,
                ..
            } => {
                if let Some(op) = operand {
                    self.expand_expr_in_place(op, module_path)?;
                }
                for (c, t) in whens {
                    self.expand_expr_in_place(c, module_path)?;
                    self.expand_expr_in_place(t, module_path)?;
                }
                if let Some(el) = else_expr {
                    self.expand_expr_in_place(el, module_path)?;
                }
            }
            Expr::Subquery { stmt, .. } | Expr::Exists { stmt, .. } => {
                self.expand_statement(stmt, module_path)?;
            }
            Expr::Column { .. }
            | Expr::Literal { .. }
            | Expr::TypedLiteral { .. }
            | Expr::Interval { .. }
            | Expr::Param { .. }
            | Expr::BindParam { .. }
            | Expr::Star { .. } => {}
        }
        Ok(())
    }

    fn rewrite_tf(
        &self,
        tf: &mut TableFactor,
        module_path: &Path,
        lifted_map: &HashMap<CallKey, String>,
        shadowed: &HashSet<String>,
    ) -> Result<(), Vec<Diagnostic>> {
        match tf {
            TableFactor::FnCall { call, alias, range } => {
                let Some((target_path, fn_def)) = self.project.get_fn(module_path, &call.name)
                else {
                    for arg in &mut call.args {
                        self.expand_expr_in_place(arg, module_path)?;
                    }
                    if let Some(orig) = self
                        .project
                        .get_extern_original_name(module_path, &call.name)
                    {
                        if orig != call.name {
                            call.name = orig.to_string();
                            call.raw_name = sql_ident(orig);
                        }
                    }
                    return Ok(());
                };
                if !table_arg_references_any(&call.args, &fn_def.params, shadowed) {
                    if let Some((key, _, _)) = self.call_key(call, module_path)? {
                        if let Some(cte_name) = lifted_map.get(&key) {
                            *tf = TableFactor::Table {
                                name: cte_name.clone(),
                                alias: alias.clone(),
                                range: *range,
                            };
                            return Ok(());
                        }
                    }
                }
                let expanded =
                    self.expand_fn_body(target_path, fn_def, &call.args, module_path)?;
                let subq_alias = alias.clone().unwrap_or(TableAlias {
                    name: fn_def.name.clone(),
                    columns: Vec::new(),
                });
                *tf = TableFactor::Subquery {
                    stmt: Box::new(expanded),
                    alias: Some(subq_alias),
                    range: *range,
                };
            }
            TableFactor::Subquery { stmt, .. } => {
                self.rewrite_stmt(stmt, module_path, lifted_map, shadowed, false)?;
            }
            TableFactor::Table { .. } | TableFactor::Param { .. } => {}
        }
        Ok(())
    }
}

fn stmt_cte_names(stmt: &Stmt) -> HashSet<String> {
    let with_opt = match stmt {
        Stmt::Select(s) => s.with.as_ref(),
        Stmt::SetOp(so) => return stmt_cte_names(&so.left),
        Stmt::Update(u) => u.with.as_ref(),
        Stmt::Delete(d) => d.with.as_ref(),
        Stmt::Insert(i) => i.with.as_ref(),
    };
    with_opt
        .map(|w| w.ctes.iter().map(|c| c.name.clone()).collect())
        .unwrap_or_default()
}

fn rewrite_outer_qualifiers_expr(expr: &mut Expr, qual_rewrites: &HashMap<String, String>) {
    match expr {
        Expr::Column {
            table: Some(t), ..
        } => {
            if let Some(new_q) = qual_rewrites.get(t.as_str()) {
                *t = new_q.clone();
            }
        }
        Expr::Call(c) => {
            for arg in &mut c.args {
                rewrite_outer_qualifiers_expr(arg, qual_rewrites);
            }
        }
        Expr::Paren { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::IsNull { expr: inner, .. }
        | Expr::Extract { expr: inner, .. } => {
            rewrite_outer_qualifiers_expr(inner, qual_rewrites);
        }
        Expr::Binary { left, right, .. } => {
            rewrite_outer_qualifiers_expr(left, qual_rewrites);
            rewrite_outer_qualifiers_expr(right, qual_rewrites);
        }
        Expr::InList {
            expr: inner, list, ..
        } => {
            rewrite_outer_qualifiers_expr(inner, qual_rewrites);
            for item in list {
                rewrite_outer_qualifiers_expr(item, qual_rewrites);
            }
        }
        Expr::Between {
            expr: inner,
            low,
            high,
            ..
        } => {
            rewrite_outer_qualifiers_expr(inner, qual_rewrites);
            rewrite_outer_qualifiers_expr(low, qual_rewrites);
            rewrite_outer_qualifiers_expr(high, qual_rewrites);
        }
        Expr::Filter {
            agg, where_expr, ..
        } => {
            rewrite_outer_qualifiers_expr(agg, qual_rewrites);
            rewrite_outer_qualifiers_expr(where_expr, qual_rewrites);
        }
        Expr::Over {
            expr: inner,
            partition_by,
            order_by,
            ..
        } => {
            rewrite_outer_qualifiers_expr(inner, qual_rewrites);
            for p in partition_by {
                rewrite_outer_qualifiers_expr(p, qual_rewrites);
            }
            for o in order_by {
                rewrite_outer_qualifiers_expr(&mut o.expr, qual_rewrites);
            }
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
            ..
        } => {
            if let Some(op) = operand {
                rewrite_outer_qualifiers_expr(op, qual_rewrites);
            }
            for (c, t) in whens {
                rewrite_outer_qualifiers_expr(c, qual_rewrites);
                rewrite_outer_qualifiers_expr(t, qual_rewrites);
            }
            if let Some(el) = else_expr {
                rewrite_outer_qualifiers_expr(el, qual_rewrites);
            }
        }
        Expr::Subquery { stmt, .. } | Expr::Exists { stmt, .. } => {
            rewrite_outer_qualifiers_stmt(stmt, qual_rewrites);
        }
        _ => {}
    }
}

fn rewrite_outer_qualifiers_stmt(stmt: &mut Stmt, qual_rewrites: &HashMap<String, String>) {
    match stmt {
        Stmt::Select(s) => {
            for j in &mut s.joins {
                if let Some(on) = &mut j.on {
                    rewrite_outer_qualifiers_expr(on, qual_rewrites);
                }
            }
            for e in &mut s.distinct_on {
                rewrite_outer_qualifiers_expr(e, qual_rewrites);
            }
            for item in &mut s.projection {
                match item {
                    SelectItem::QualifiedStar { table, .. } => {
                        if let Some(new_q) = qual_rewrites.get(table.as_str()) {
                            *table = new_q.clone();
                        }
                    }
                    SelectItem::Expr { expr, .. } => {
                        rewrite_outer_qualifiers_expr(expr, qual_rewrites);
                    }
                    SelectItem::Star { .. } => {}
                }
            }
            if let Some(sel) = &mut s.selection {
                rewrite_outer_qualifiers_expr(sel, qual_rewrites);
            }
            for g in &mut s.group_by {
                rewrite_outer_qualifiers_expr(g, qual_rewrites);
            }
            if let Some(h) = &mut s.having {
                rewrite_outer_qualifiers_expr(h, qual_rewrites);
            }
            for o in &mut s.order_by {
                rewrite_outer_qualifiers_expr(&mut o.expr, qual_rewrites);
            }
            if let Some(e) = &mut s.limit {
                rewrite_outer_qualifiers_expr(e, qual_rewrites);
            }
            if let Some(e) = &mut s.offset {
                rewrite_outer_qualifiers_expr(e, qual_rewrites);
            }
        }
        Stmt::SetOp(so) => {
            rewrite_outer_qualifiers_stmt(&mut so.left, qual_rewrites);
            rewrite_outer_qualifiers_stmt(&mut so.right, qual_rewrites);
        }
        _ => {}
    }
}

fn expr_references_any_table_name(expr: &Expr, names: &HashSet<String>) -> bool {
    match expr {
        Expr::Column {
            table: None, name, ..
        } => names.contains(name),
        Expr::Call(c) => c
            .args
            .iter()
            .any(|a| expr_references_any_table_name(a, names)),
        _ => false,
    }
}

fn table_arg_references_any(
    args: &[Expr],
    params: &[Param],
    names: &HashSet<String>,
) -> bool {
    if names.is_empty() {
        return false;
    }
    args.iter()
        .zip(params.iter())
        .any(|(arg, param)| param.is_table() && expr_references_any_table_name(arg, names))
}

// =============================================================================
// Postgres SQL emitter
// =============================================================================

fn indent_str(level: usize) -> String {
    "  ".repeat(level)
}

pub fn format_stmt(stmt: &Stmt, indent: usize) -> String {
    match stmt {
        Stmt::Select(s) => format_select(s, indent),
        Stmt::SetOp(so) => format_set_op(so, indent),
        Stmt::Update(u) => format_update(u, indent),
        Stmt::Delete(d) => format_delete(d, indent),
        Stmt::Insert(i) => format_insert(i, indent),
    }
}

fn format_order_items(items: &[OrderItem]) -> String {
    items
        .iter()
        .map(|o| {
            let mut part = format_expr(&o.expr);
            if let Some(desc) = o.desc {
                part.push_str(if desc { " DESC" } else { " ASC" });
            }
            if let Some(nf) = o.nulls_first {
                part.push_str(if nf { " NULLS FIRST" } else { " NULLS LAST" });
            }
            part
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_set_op(so: &SetOpStmt, indent: usize) -> String {
    let pad = indent_str(indent);
    let op = if so.all {
        format!("{} ALL", so.op.as_sql())
    } else {
        so.op.as_sql().to_string()
    };
    let mut out = format!(
        "{}\n{pad}{op}\n{}",
        format_stmt(&so.left, indent),
        format_stmt(&so.right, indent)
    );
    if !so.order_by.is_empty() {
        out.push_str(&format!("\n{pad}ORDER BY {}", format_order_items(&so.order_by)));
    }
    if let Some(lim) = &so.limit {
        out.push_str(&format!("\n{pad}LIMIT {}", format_expr(lim)));
    }
    if let Some(off) = &so.offset {
        out.push_str(&format!("\n{pad}OFFSET {}", format_expr(off)));
    }
    if let Some(lock) = &so.lock_clause {
        out.push_str(&format!("\n{pad}{lock}"));
    }
    out
}

fn format_with(w: &WithClause, indent: usize) -> String {
    let pad = indent_str(indent);
    let rec = if w.recursive { "RECURSIVE " } else { "" };
    let ctes = w
        .ctes
        .iter()
        .map(|c| {
            let mat = match c.materialized {
                Some(true) => "MATERIALIZED ",
                Some(false) => "NOT MATERIALIZED ",
                None => "",
            };
            let body = match &c.body {
                CteBody::Stmt(s) => format_stmt(s, indent + 1),
                CteBody::Call(call) => format_call(call),
            };
            format!("{} AS {}(\n{}\n{})", sql_ident(&c.name), mat, body, pad)
        })
        .collect::<Vec<_>>()
        .join(&format!(",\n{pad}"));
    format!("{pad}WITH {rec}{ctes}\n")
}

fn format_select(s: &SelectStmt, indent: usize) -> String {
    let pad = indent_str(indent);
    let mut out = String::new();
    if let Some(w) = &s.with {
        out.push_str(&format_with(w, indent));
    }
    let dist = if !s.distinct_on.is_empty() {
        let on_exprs = s
            .distinct_on
            .iter()
            .map(format_expr)
            .collect::<Vec<_>>()
            .join(", ");
        format!("DISTINCT ON ({on_exprs}) ")
    } else if s.distinct {
        "DISTINCT ".to_string()
    } else {
        String::new()
    };
    let projs = s
        .projection
        .iter()
        .map(format_select_item)
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!("{pad}SELECT {dist}{projs}"));

    if !s.from.is_empty() {
        let froms = s
            .from
            .iter()
            .map(|tf| format_table_factor(tf, indent))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}FROM {froms}"));
    }
    for j in &s.joins {
        let jkw = match j.kind {
            JoinKind::Inner => "JOIN",
            JoinKind::Left => "LEFT JOIN",
            JoinKind::Right => "RIGHT JOIN",
            JoinKind::Full => "FULL OUTER JOIN",
            JoinKind::Cross => "CROSS JOIN",
        };
        let tbl = format_table_factor(&j.table, indent);
        out.push_str(&format!("\n{pad}{jkw} {tbl}"));
        if let Some(on) = &j.on {
            out.push_str(&format!(" ON {}", format_expr(on)));
        }
    }
    if let Some(w) = &s.selection {
        out.push_str(&format!("\n{pad}WHERE {}", format_expr(w)));
    }
    if !s.group_by.is_empty() {
        let gs = s
            .group_by
            .iter()
            .map(format_expr)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}GROUP BY {gs}"));
    }
    if let Some(h) = &s.having {
        out.push_str(&format!("\n{pad}HAVING {}", format_expr(h)));
    }
    if !s.order_by.is_empty() {
        let os = s
            .order_by
            .iter()
            .map(|o| {
                let mut part = format_expr(&o.expr);
                if let Some(desc) = o.desc {
                    part.push_str(if desc { " DESC" } else { " ASC" });
                }
                if let Some(nf) = o.nulls_first {
                    part.push_str(if nf { " NULLS FIRST" } else { " NULLS LAST" });
                }
                part
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}ORDER BY {os}"));
    }
    if let Some(lim) = &s.limit {
        out.push_str(&format!("\n{pad}LIMIT {}", format_expr(lim)));
    }
    if let Some(off) = &s.offset {
        out.push_str(&format!("\n{pad}OFFSET {}", format_expr(off)));
    }
    if let Some(lock) = &s.lock_clause {
        out.push_str(&format!("\n{pad}{lock}"));
    }
    out
}

fn format_update(u: &UpdateStmt, indent: usize) -> String {
    let pad = indent_str(indent);
    let mut out = String::new();
    if let Some(w) = &u.with {
        out.push_str(&format_with(w, indent));
    }
    let target = format_table_factor(&u.target, indent);
    let sets = u
        .assignments
        .iter()
        .map(|(c, e)| format!("{} = {}", sql_ident(c), format_expr(e)))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!("{pad}UPDATE {target}\n{pad}SET {sets}"));
    if !u.from.is_empty() {
        let froms = u
            .from
            .iter()
            .map(|tf| format_table_factor(tf, indent))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}FROM {froms}"));
    }
    if let Some(w) = &u.selection {
        out.push_str(&format!("\n{pad}WHERE {}", format_expr(w)));
    }
    if !u.returning.is_empty() {
        let rets = u
            .returning
            .iter()
            .map(format_select_item)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}RETURNING {rets}"));
    }
    out
}

fn format_delete(d: &DeleteStmt, indent: usize) -> String {
    let pad = indent_str(indent);
    let mut out = String::new();
    if let Some(w) = &d.with {
        out.push_str(&format_with(w, indent));
    }
    let target = format_table_factor(&d.target, indent);
    out.push_str(&format!("{pad}DELETE FROM {target}"));
    if !d.using.is_empty() {
        let usings = d
            .using
            .iter()
            .map(|tf| format_table_factor(tf, indent))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}USING {usings}"));
    }
    if let Some(w) = &d.selection {
        out.push_str(&format!("\n{pad}WHERE {}", format_expr(w)));
    }
    if !d.returning.is_empty() {
        let rets = d
            .returning
            .iter()
            .map(format_select_item)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}RETURNING {rets}"));
    }
    out
}

fn format_insert(i: &InsertStmt, indent: usize) -> String {
    let pad = indent_str(indent);
    let mut out = String::new();
    if let Some(w) = &i.with {
        out.push_str(&format_with(w, indent));
    }
    let target = format_table_factor(&i.target, indent);
    if i.columns.is_empty() {
        out.push_str(&format!("{pad}INSERT INTO {target}"));
    } else {
        let cols = i
            .columns
            .iter()
            .map(|c| sql_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("{pad}INSERT INTO {target} ({cols})"));
    }
    if !i.values.is_empty() {
        let rows = i
            .values
            .iter()
            .map(|row| {
                let vals = row
                    .iter()
                    .map(format_expr)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({vals})")
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}VALUES {rows}"));
    }
    if let Some(q) = &i.query {
        out.push('\n');
        out.push_str(&format_stmt(q, indent));
    }
    if let Some(oc) = &i.on_conflict {
        out.push_str(&format!("\n{pad}ON CONFLICT"));
        if let Some(target) = &oc.target {
            match target {
                ConflictTarget::Columns {
                    columns,
                    where_clause,
                } => {
                    let cols = columns
                        .iter()
                        .map(|c| sql_ident(c))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push_str(&format!(" ({cols})"));
                    if let Some(wc) = where_clause {
                        out.push_str(&format!(" WHERE {}", format_expr(wc)));
                    }
                }
                ConflictTarget::Constraint(name) => {
                    out.push_str(&format!(" ON CONSTRAINT {}", sql_ident(name)));
                }
            }
        }
        match &oc.action {
            ConflictAction::DoNothing => out.push_str(" DO NOTHING"),
            ConflictAction::DoUpdate {
                assignments,
                selection,
            } => {
                let sets = assignments
                    .iter()
                    .map(|(col, expr)| format!("{} = {}", sql_ident(col), format_expr(expr)))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!(" DO UPDATE SET {sets}"));
                if let Some(sel) = selection {
                    out.push_str(&format!(" WHERE {}", format_expr(sel)));
                }
            }
        }
    }
    if !i.returning.is_empty() {
        let rets = i
            .returning
            .iter()
            .map(format_select_item)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n{pad}RETURNING {rets}"));
    }
    out
}

fn format_alias(alias: &Option<TableAlias>) -> String {
    match alias {
        Some(a) if !a.columns.is_empty() => {
            let cols: Vec<String> = a.columns.iter().map(|c| sql_ident(c)).collect();
            format!(" AS {}({})", sql_ident(&a.name), cols.join(", "))
        }
        Some(a) => format!(" AS {}", sql_ident(&a.name)),
        None => String::new(),
    }
}

fn format_table_factor(tf: &TableFactor, indent: usize) -> String {
    let pad = indent_str(indent);
    match tf {
        TableFactor::Table { name, alias, .. } => {
            format!("{}{}", sql_qualified_ident(name), format_alias(alias))
        }
        TableFactor::FnCall { call, alias, .. } => {
            format!("{}{}", format_call(call), format_alias(alias))
        }
        TableFactor::Subquery { stmt, alias, .. } => {
            let inner = format_stmt(stmt, indent + 1);
            format!("(\n{inner}\n{pad}){}", format_alias(alias))
        }
        TableFactor::Param { name, alias, .. } => format!("${name}{}", format_alias(alias)),
    }
}

fn format_select_item(item: &SelectItem) -> String {
    match item {
        SelectItem::Star { .. } => "*".to_string(),
        SelectItem::QualifiedStar { table, .. } => format!("{}.*", sql_qualified_ident(table)),
        SelectItem::Expr { expr, alias, .. } => match alias {
            Some(a) => format!("{} AS {}", format_expr(expr), sql_ident(a)),
            None => format_expr(expr),
        },
    }
}

fn format_call(call: &CallExpr) -> String {
    let dist = if call.distinct { "DISTINCT " } else { "" };
    let args = call
        .args
        .iter()
        .map(format_expr)
        .collect::<Vec<_>>()
        .join(", ");
    let order = if call.order_by.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", format_order_items(&call.order_by))
    };
    format!("{}({dist}{args}{order})", call.raw_name)
}

fn is_plain_star_filter(sel: &SelectStmt) -> bool {
    sel.with.is_none()
        && !sel.distinct
        && sel.distinct_on.is_empty()
        && (sel.projection.is_empty()
            || matches!(sel.projection.as_slice(), [SelectItem::Star { .. }]))
        && sel.from.len() == 1
        && sel.joins.is_empty()
        && sel.group_by.is_empty()
        && sel.having.is_none()
        && sel.order_by.is_empty()
        && sel.limit.is_none()
        && sel.offset.is_none()
        && sel.lock_clause.is_none()
}

fn expr_has_qualified_col(expr: &Expr) -> bool {
    match expr {
        Expr::Column { table: Some(_), .. } => true,
        Expr::Paren { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::IsNull { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Extract { expr: inner, .. } => expr_has_qualified_col(inner),
        Expr::Binary { left, right, .. } => {
            expr_has_qualified_col(left) || expr_has_qualified_col(right)
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            expr_has_qualified_col(expr)
                || expr_has_qualified_col(low)
                || expr_has_qualified_col(high)
        }
        Expr::InList { expr, list, .. } => {
            expr_has_qualified_col(expr) || list.iter().any(expr_has_qualified_col)
        }
        Expr::Call(c) => {
            c.args.iter().any(expr_has_qualified_col)
                || c.order_by.iter().any(|o| expr_has_qualified_col(&o.expr))
        }
        Expr::Filter {
            agg, where_expr, ..
        } => expr_has_qualified_col(agg) || expr_has_qualified_col(where_expr),
        Expr::Case {
            operand,
            whens,
            else_expr,
            ..
        } => {
            operand.as_deref().is_some_and(expr_has_qualified_col)
                || whens
                    .iter()
                    .any(|(w, t)| expr_has_qualified_col(w) || expr_has_qualified_col(t))
                || else_expr.as_deref().is_some_and(expr_has_qualified_col)
        }
        Expr::Exists { .. } | Expr::Subquery { .. } => true,
        _ => false,
    }
}

fn wrap_for_and(expr: Expr) -> Expr {
    match &expr {
        Expr::Binary { op, range, .. } if op.eq_ignore_ascii_case("or") => {
            let r = *range;
            Expr::Paren {
                inner: Box::new(expr),
                range: r,
            }
        }
        _ => expr,
    }
}

fn combine_and(a: Option<Expr>, b: Option<Expr>) -> Option<Expr> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(l), Some(r)) => {
            let range = l.range();
            Some(Expr::Binary {
                left: Box::new(wrap_for_and(l)),
                op: "AND".to_string(),
                right: Box::new(wrap_for_and(r)),
                range,
            })
        }
    }
}

fn flatten_simple_subqueries_tf(tf: &mut TableFactor) {
    if let TableFactor::Subquery { stmt, .. } = tf {
        flatten_simple_subqueries_stmt(stmt);
    }
}

fn flatten_simple_subqueries_expr(expr: &mut Expr) {
    match expr {
        Expr::Exists { stmt, .. } | Expr::Subquery { stmt, .. } => {
            flatten_simple_subqueries_stmt(stmt);
        }
        Expr::Paren { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::IsNull { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Extract { expr: inner, .. } => flatten_simple_subqueries_expr(inner),
        Expr::Binary { left, right, .. } => {
            flatten_simple_subqueries_expr(left);
            flatten_simple_subqueries_expr(right);
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            flatten_simple_subqueries_expr(expr);
            flatten_simple_subqueries_expr(low);
            flatten_simple_subqueries_expr(high);
        }
        Expr::InList { expr, list, .. } => {
            flatten_simple_subqueries_expr(expr);
            for e in list {
                flatten_simple_subqueries_expr(e);
            }
        }
        Expr::Call(c) => {
            for a in &mut c.args {
                flatten_simple_subqueries_expr(a);
            }
            for o in &mut c.order_by {
                flatten_simple_subqueries_expr(&mut o.expr);
            }
        }
        Expr::Filter {
            agg, where_expr, ..
        } => {
            flatten_simple_subqueries_expr(agg);
            flatten_simple_subqueries_expr(where_expr);
        }
        Expr::Over {
            expr,
            partition_by,
            order_by,
            ..
        } => {
            flatten_simple_subqueries_expr(expr);
            for e in partition_by {
                flatten_simple_subqueries_expr(e);
            }
            for o in order_by {
                flatten_simple_subqueries_expr(&mut o.expr);
            }
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
            ..
        } => {
            if let Some(o) = operand {
                flatten_simple_subqueries_expr(o);
            }
            for (w, t) in whens {
                flatten_simple_subqueries_expr(w);
                flatten_simple_subqueries_expr(t);
            }
            if let Some(e) = else_expr {
                flatten_simple_subqueries_expr(e);
            }
        }
        _ => {}
    }
}

fn flatten_simple_subqueries_stmt(stmt: &mut Stmt) {
    match stmt {
        Stmt::Select(sel) => {
            if let Some(w) = &mut sel.with {
                for cte in &mut w.ctes {
                    if let CteBody::Stmt(inner) = &mut cte.body {
                        flatten_simple_subqueries_stmt(inner);
                    }
                }
            }
            for tf in &mut sel.from {
                flatten_simple_subqueries_tf(tf);
            }
            for j in &mut sel.joins {
                flatten_simple_subqueries_tf(&mut j.table);
                if let Some(on) = &mut j.on {
                    flatten_simple_subqueries_expr(on);
                }
            }
            for item in &mut sel.projection {
                if let SelectItem::Expr { expr, .. } = item {
                    flatten_simple_subqueries_expr(expr);
                }
            }
            if let Some(w) = &mut sel.selection {
                flatten_simple_subqueries_expr(w);
            }
            if let Some(h) = &mut sel.having {
                flatten_simple_subqueries_expr(h);
            }
            for o in &mut sel.order_by {
                flatten_simple_subqueries_expr(&mut o.expr);
            }

            // Merge redundant `SELECT * FROM (SELECT * FROM base WHERE a) AS x WHERE b`
            if is_plain_star_filter(sel)
                && !sel.selection.as_ref().is_some_and(expr_has_qualified_col)
            {
                let can_flatten = matches!(
                    &sel.from[0],
                    TableFactor::Subquery { stmt: inner_stmt, alias, .. }
                    if alias.as_ref().is_none_or(|a| a.columns.is_empty())
                        && matches!(inner_stmt.as_ref(), Stmt::Select(inner_sel) if is_plain_star_filter(inner_sel))
                );
                if can_flatten {
                    if let TableFactor::Subquery { stmt: inner_stmt, .. } = sel.from.remove(0) {
                        if let Stmt::Select(inner_sel) = *inner_stmt {
                            sel.from = inner_sel.from;
                            sel.selection = combine_and(inner_sel.selection, sel.selection.take());
                        }
                    }
                }
            }
        }
        Stmt::SetOp(so) => {
            flatten_simple_subqueries_stmt(&mut so.left);
            flatten_simple_subqueries_stmt(&mut so.right);
        }
        Stmt::Update(u) => {
            if let Some(w) = &mut u.with {
                for cte in &mut w.ctes {
                    if let CteBody::Stmt(inner) = &mut cte.body {
                        flatten_simple_subqueries_stmt(inner);
                    }
                }
            }
            for tf in &mut u.from {
                flatten_simple_subqueries_tf(tf);
            }
            for j in &mut u.joins {
                flatten_simple_subqueries_tf(&mut j.table);
            }
            for (_, rhs) in &mut u.assignments {
                flatten_simple_subqueries_expr(rhs);
            }
            if let Some(w) = &mut u.selection {
                flatten_simple_subqueries_expr(w);
            }
        }
        Stmt::Delete(d) => {
            if let Some(w) = &mut d.with {
                for cte in &mut w.ctes {
                    if let CteBody::Stmt(inner) = &mut cte.body {
                        flatten_simple_subqueries_stmt(inner);
                    }
                }
            }
            for tf in &mut d.using {
                flatten_simple_subqueries_tf(tf);
            }
            if let Some(w) = &mut d.selection {
                flatten_simple_subqueries_expr(w);
            }
        }
        Stmt::Insert(i) => {
            if let Some(w) = &mut i.with {
                for cte in &mut w.ctes {
                    if let CteBody::Stmt(inner) = &mut cte.body {
                        flatten_simple_subqueries_stmt(inner);
                    }
                }
            }
            if let Some(q) = &mut i.query {
                flatten_simple_subqueries_stmt(q);
            }
        }
    }
}

pub fn format_expr(expr: &Expr) -> String {
    match expr {
        Expr::Literal { value, .. } => match value {
            Literal::Number(n) => n.clone(),
            Literal::String(s) => format!("'{}'", s.replace('\'', "''")),
            Literal::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
            Literal::Null => "NULL".to_string(),
        },
        Expr::TypedLiteral {
            type_sql, value, ..
        } => {
            format!(
                "{} '{}'",
                type_sql.to_ascii_uppercase(),
                value.replace('\'', "''")
            )
        }
        Expr::Interval { value, .. } => format!("INTERVAL '{}'", value.replace('\'', "''")),
        Expr::Param { name, .. } => format!("${name}"),
        Expr::BindParam { index, .. } => format!("${index}"),
        Expr::Column { table, name, .. } => match table {
            Some(t) => format!("{}.{}", sql_qualified_ident(t), sql_ident(name)),
            None => sql_ident(name),
        },
        Expr::Star { .. } => "*".to_string(),
        Expr::Paren { inner, .. } => format!("({})", format_expr(inner)),
        Expr::Unary { op, expr, .. } => {
            if op == "NOT" {
                format!("NOT {}", format_expr(expr))
            } else {
                format!("{op}{}", format_expr(expr))
            }
        }
        Expr::Binary {
            left, op, right, ..
        } => format!("{} {op} {}", format_expr(left), format_expr(right)),
        Expr::IsNull {
            expr,
            negated,
            target,
            ..
        } => {
            let not = if *negated { "NOT " } else { "" };
            format!("{} IS {not}{target}", format_expr(expr))
        }
        Expr::InList {
            expr,
            negated,
            list,
            ..
        } => {
            let not = if *negated { "NOT " } else { "" };
            let items = list.iter().map(format_expr).collect::<Vec<_>>().join(", ");
            format!("{} {not}IN ({items})", format_expr(expr))
        }
        Expr::Between {
            expr,
            negated,
            low,
            high,
            ..
        } => {
            let not = if *negated { "NOT " } else { "" };
            format!(
                "{} {not}BETWEEN {} AND {}",
                format_expr(expr),
                format_expr(low),
                format_expr(high)
            )
        }
        Expr::Exists { stmt, .. } => format!("EXISTS ({})", format_stmt(stmt, 0)),
        Expr::Extract { field, expr, .. } => {
            format!("EXTRACT({field} FROM {})", format_expr(expr))
        }
        Expr::Over {
            expr,
            partition_by,
            order_by,
            frame,
            ..
        } => {
            let mut spec_parts = Vec::new();
            if !partition_by.is_empty() {
                let ps = partition_by
                    .iter()
                    .map(format_expr)
                    .collect::<Vec<_>>()
                    .join(", ");
                spec_parts.push(format!("PARTITION BY {ps}"));
            }
            if !order_by.is_empty() {
                spec_parts.push(format!("ORDER BY {}", format_order_items(order_by)));
            }
            if let Some(f) = frame {
                spec_parts.push(f.clone());
            }
            format!("{} OVER ({})", format_expr(expr), spec_parts.join(" "))
        }
        Expr::Cast { expr, type_sql, .. } => {
            format!("{}::{}", format_expr(expr), type_sql)
        }
        Expr::Call(c) => format_call(c),
        Expr::Filter {
            agg, where_expr, ..
        } => format!("{} FILTER (WHERE {})", format_expr(agg), format_expr(where_expr)),
        Expr::Case {
            operand,
            whens,
            else_expr,
            ..
        } => {
            let mut out = String::from("CASE");
            if let Some(op) = operand {
                out.push(' ');
                out.push_str(&format_expr(op));
            }
            for (c, t) in whens {
                out.push_str(&format!(" WHEN {} THEN {}", format_expr(c), format_expr(t)));
            }
            if let Some(el) = else_expr {
                out.push_str(&format!(" ELSE {}", format_expr(el)));
            }
            out.push_str(" END");
            out
        }
        Expr::Subquery { stmt, .. } => format!("({})", format_stmt(stmt, 0)),
    }
}
