//! `orcherd task ...` CLI subcommand handler.

use crate::{
    board::target_and_text,
    cli::{
        GlobalFlags, execute_op, parse_list_arg, read_optional_file_or_inline,
        read_required_file_or_inline, req_val,
    },
    retention::parse_archive_cutoff_args,
};
use orcherd_core::{Op, TaskPriority, TaskStatus};
use std::{path::PathBuf, str::FromStr};

pub fn handle_task(args: &[String], global: &GlobalFlags) -> Result<i32, String> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { &[] } else { &args[1..] };
    match sub {
        "create" => {
            let mut title = None;
            let mut spec = None;
            let mut spec_file = None;
            let mut priority = TaskPriority::default();
            let mut deps = Vec::new();
            let mut assign = None;
            let mut reviewer = None;
            let mut issue_ref = None;
            let mut parent_id = None;
            let mut placement = None;
            let mut budget_minutes = None;
            let mut budget_tokens = None;
            let mut gates = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--title" => {
                        i += 1;
                        title = Some(req_val(rest, i, "--title")?.to_owned());
                    }
                    "--spec-file" => {
                        i += 1;
                        spec_file = Some(PathBuf::from(req_val(rest, i, "--spec-file")?));
                    }
                    "--spec" => {
                        i += 1;
                        spec = Some(req_val(rest, i, "--spec")?.to_owned());
                    }
                    "--priority" => {
                        i += 1;
                        priority = TaskPriority::from_str(req_val(rest, i, "--priority")?)
                            .map_err(|e| e.to_string())?;
                    }
                    "--deps" => {
                        i += 1;
                        deps.extend(parse_list_arg(req_val(rest, i, "--deps")?));
                    }
                    "--assign" | "--to" => {
                        i += 1;
                        assign = Some(req_val(rest, i, "--assign")?.to_owned());
                    }
                    "--reviewer" => {
                        i += 1;
                        reviewer = Some(req_val(rest, i, "--reviewer")?.to_owned());
                    }
                    "--issue" => {
                        i += 1;
                        issue_ref = Some(req_val(rest, i, "--issue")?.to_owned());
                    }
                    "--parent" => {
                        i += 1;
                        parent_id = Some(req_val(rest, i, "--parent")?.to_owned());
                    }
                    "--placement" => {
                        i += 1;
                        placement = Some(req_val(rest, i, "--placement")?.to_owned());
                    }
                    "--budget-minutes" => {
                        i += 1;
                        budget_minutes = Some(
                            req_val(rest, i, "--budget-minutes")?
                                .parse::<u32>()
                                .map_err(|e| format!("invalid `--budget-minutes`: {e}"))?,
                        );
                    }
                    "--budget-tokens" => {
                        i += 1;
                        budget_tokens = Some(
                            req_val(rest, i, "--budget-tokens")?
                                .parse::<u64>()
                                .map_err(|e| format!("invalid `--budget-tokens`: {e}"))?,
                        );
                    }
                    "--gate" => {
                        i += 1;
                        gates.push(req_val(rest, i, "--gate")?.to_owned());
                    }
                    other => return Err(format!("unknown `task create` option `{other}`")),
                }
                i += 1;
            }
            let spec = read_required_file_or_inline(spec_file.as_deref(), spec, "--spec-file")?;
            execute_op(
                Op::TaskCreate {
                    title,
                    spec,
                    priority,
                    deps,
                    assign,
                    reviewer,
                    issue_ref,
                    parent_id,
                    placement,
                    budget_minutes,
                    budget_tokens,
                    gates,
                },
                global,
            )
        }
        "list" => {
            let mut status = None;
            let mut ready_only = false;
            let mut include_all = false;
            let mut include_archived = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--ready" => ready_only = true,
                    "--all" => include_all = true,
                    "--archived" => include_archived = true,
                    "--status" => {
                        i += 1;
                        let raw = req_val(rest, i, "--status")?;
                        if raw == "all" {
                            include_all = true;
                        } else {
                            status = Some(TaskStatus::from_str(raw).map_err(|e| e.to_string())?);
                        }
                    }
                    "--brief" => {}
                    other => return Err(format!("unknown `task list` option `{other}`")),
                }
                i += 1;
            }
            execute_op(
                Op::TaskList {
                    status,
                    ready_only,
                    include_all,
                    include_archived,
                },
                global,
            )
        }
        "show" => {
            let task_id = rest
                .first()
                .ok_or_else(|| "`task show <task_id>` requires a task ID".to_owned())?
                .clone();
            execute_op(Op::TaskShow { task_id }, global)
        }
        "assign" => {
            let task_id = rest
                .first()
                .ok_or_else(|| "`task assign <task_id>` requires a task ID".to_owned())?
                .clone();
            let mut to_seat = None;
            let mut reviewer = None;
            let mut spec_file = None;
            let mut spec = None;
            let mut override_wip = false;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--to" | "--assign" => {
                        i += 1;
                        to_seat = Some(req_val(rest, i, "--to")?.to_owned());
                    }
                    "--reviewer" => {
                        i += 1;
                        reviewer = Some(req_val(rest, i, "--reviewer")?.to_owned());
                    }
                    "--spec-file" => {
                        i += 1;
                        spec_file = Some(PathBuf::from(req_val(rest, i, "--spec-file")?));
                    }
                    "--spec" => {
                        i += 1;
                        spec = Some(req_val(rest, i, "--spec")?.to_owned());
                    }
                    "--override" => override_wip = true,
                    other => return Err(format!("unknown `task assign` option `{other}`")),
                }
                i += 1;
            }
            let to_seat =
                to_seat.ok_or_else(|| "`task assign` requires `--to <seat>`".to_owned())?;
            let spec = read_optional_file_or_inline(spec_file.as_deref(), spec, "--spec-file")?;
            execute_op(
                Op::TaskAssign {
                    task_id,
                    to_seat,
                    reviewer,
                    spec,
                    override_wip,
                },
                global,
            )
        }
        "claim" => {
            let mut task_id = None;
            let mut override_wip = false;
            for arg in rest {
                match arg.as_str() {
                    "--override" => override_wip = true,
                    val if !val.starts_with('-') && task_id.is_none() => {
                        task_id = Some(val.to_owned());
                    }
                    other => return Err(format!("unknown `task claim` option `{other}`")),
                }
            }
            let task_id =
                task_id.ok_or_else(|| "`task claim <task_id>` requires a task ID".to_owned())?;
            execute_op(
                Op::TaskClaim {
                    task_id,
                    override_wip,
                },
                global,
            )
        }
        "update" => {
            let mut task_id = None;
            let mut status = None;
            let mut priority = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--id" | "--task" => {
                        i += 1;
                        task_id = Some(req_val(rest, i, "--id")?.to_owned());
                    }
                    "--status" => {
                        i += 1;
                        status = Some(
                            TaskStatus::from_str(req_val(rest, i, "--status")?)
                                .map_err(|e| e.to_string())?,
                        );
                    }
                    "--priority" => {
                        i += 1;
                        priority = Some(
                            TaskPriority::from_str(req_val(rest, i, "--priority")?)
                                .map_err(|e| e.to_string())?,
                        );
                    }
                    val if !val.starts_with('-') && task_id.is_none() => {
                        task_id = Some(val.to_owned());
                    }
                    other => return Err(format!("unknown `task update` option `{other}`")),
                }
                i += 1;
            }
            let task_id = task_id.ok_or_else(|| "`task update` requires `<task_id>`".to_owned())?;
            if status.is_none() && priority.is_none() {
                return Err(
                    "`task update` requires `--status <status>` and/or `--priority <P0..P3>`"
                        .to_owned(),
                );
            }
            execute_op(
                Op::TaskUpdate {
                    task_id,
                    status,
                    priority,
                },
                global,
            )
        }
        "reopen" => {
            let (task, spec) = target_and_text(rest, "task reopen <task_id>", "--spec")?;
            execute_op(Op::TaskReopen { task, spec }, global)
        }
        "archive" => {
            let done_before = parse_archive_cutoff_args(rest, "--done-before", "task archive")?;
            execute_op(
                Op::TaskArchive {
                    done_before,
                    limit: None,
                },
                global,
            )
        }
        other => Err(format!("unknown `task` subcommand `{other}`")),
    }
}
