//! Comparison and planning: turn two snapshots into a [`SyncPlan`].

use crate::model::*;
use std::collections::BTreeSet;

/// Decide whether two file entries differ, honoring the compare options.
///
/// Rules:
/// * Different size -> differ.
/// * If both have hashes available -> compare hashes (authoritative).
/// * Otherwise compare mtime within tolerance.
pub fn files_differ(a: &FileEntry, b: &FileEntry, opts: &CompareOptions) -> bool {
    if a.size != b.size {
        return true;
    }
    if let (Some(ha), Some(hb)) = (&a.hash, &b.hash) {
        return ha != hb;
    }
    let dt = (a.mtime - b.mtime).abs();
    if dt > opts.mtime_tolerance_secs {
        return true;
    }
    // Within tolerance and equal size: treat as identical unless exact content
    // was requested but hashes are missing (caller should have hashed first).
    false
}

/// Safe entry point used by the app: refuses to plan when a scan was incomplete
/// in a way that could cause data loss.
pub fn plan(
    left: (&TreeSnapshot, bool),
    right: (&TreeSnapshot, bool),
    mode: SyncMode,
    direction: Direction,
    prev: Option<&TreeSnapshot>,
    opts: &CompareOptions,
) -> Result<SyncPlan, String> {
    for (name, (snap, complete)) in [("left", left), ("right", right)] {
        if !complete && (mode != SyncMode::OneWayUpdate || snap.entries.is_empty()) {
            return Err(format!(
                "The {name} side could not be read completely, so nothing was planned. \
                 Fix the access problem and compare again (Update mode still works with partly readable folders)."
            ));
        }
    }
    Ok(match mode {
        SyncMode::TwoWay => plan_two_way(left.0, right.0, prev, opts),
        m => match direction {
            Direction::LeftToRight => plan_one_way(left.0, right.0, direction, m, opts),
            Direction::RightToLeft => plan_one_way(right.0, left.0, direction, m, opts),
        },
    })
}

/// Resolve one conflict by making the `direction` source side win.
/// Returns false when it cannot be resolved automatically (file vs folder).
pub fn resolve_conflict(plan: &mut SyncPlan, index: usize, direction: Direction, left: &TreeSnapshot, right: &TreeSnapshot) -> bool {
    let Some(a) = plan.actions.get_mut(index) else { return false };
    if a.kind != ActionKind::Conflict { return false }
    let (src, dst) = match direction {
        Direction::LeftToRight => (left.entries.get(&a.rel), right.entries.get(&a.rel)),
        Direction::RightToLeft => (right.entries.get(&a.rel), left.entries.get(&a.rel)),
    };
    let (kind, size) = match (src, dst) {
        (Some(s), Some(d)) if !s.is_dir && !d.is_dir => (ActionKind::Overwrite, s.size),
        (Some(s), None) if !s.is_dir => (ActionKind::CopyNew, s.size),
        (None, Some(d)) if !d.is_dir => (ActionKind::Delete, d.size),
        _ => return false,
    };
    a.kind = kind;
    a.size = size;
    a.direction = direction;
    a.detail = "conflict resolved by you".into();
    true
}

/// The state two-way mode remembers: only entries that are present and
/// identical on both sides. Anything that failed or is still in conflict is left
/// out, so a later run can never mistake it for a deletion.
pub fn synced_base(left: &TreeSnapshot, right: &TreeSnapshot, opts: &CompareOptions) -> TreeSnapshot {
    let mut base = TreeSnapshot::new(left.root.clone());
    for (rel, l) in &left.entries {
        if let Some(r) = right.entries.get(rel) {
            if l.is_dir == r.is_dir && (l.is_dir || !files_differ(l, r, opts)) {
                base.entries.insert(rel.clone(), l.clone());
            }
        }
    }
    base
}

/// Build a plan for one-way update (never deletes) or mirror (deletes extras).
///
/// `src` is the source snapshot, `dst` the destination snapshot. `direction`
/// records which way data flows so the UI/executor know source vs destination.
pub fn plan_one_way(
    src: &TreeSnapshot,
    dst: &TreeSnapshot,
    direction: Direction,
    mode: SyncMode,
    opts: &CompareOptions,
) -> SyncPlan {
    assert!(matches!(mode, SyncMode::OneWayUpdate | SyncMode::Mirror));
    let mut actions = Vec::new();

    // Copies / overwrites / dir creation, in sorted order for a stable preview.
    for (rel, s) in &src.entries {
        if s.is_symlink {
            continue; // never sync symlinks
        }
        match dst.entries.get(rel) {
            None => {
                if s.is_dir {
                    actions.push(Action {
                        rel: rel.clone(),
                        kind: ActionKind::CreateDir,
                        direction,
                        size: 0,
                        detail: "new directory".into(),
                    });
                } else {
                    actions.push(Action {
                        rel: rel.clone(),
                        kind: ActionKind::CopyNew,
                        direction,
                        size: s.size,
                        detail: "new file".into(),
                    });
                }
            }
            Some(d) => {
                if s.is_dir && d.is_dir {
                    continue; // directory exists on both sides -> nothing to do
                }
                if s.is_dir || d.is_dir {
                    actions.push(conflict(rel, "file on one side, folder on the other"));
                } else if files_differ(s, d, opts) {
                    let detail = if s.size != d.size {
                        format!("size {} -> {}", d.size, s.size)
                    } else {
                        "content/time differs".into()
                    };
                    actions.push(Action {
                        rel: rel.clone(),
                        kind: ActionKind::Overwrite,
                        direction,
                        size: s.size,
                        detail,
                    });
                } else {
                    actions.push(Action {
                        rel: rel.clone(),
                        kind: ActionKind::Skip,
                        direction,
                        size: s.size,
                        detail: "identical".into(),
                    });
                }
            }
        }
    }

    // Mirror mode: delete destination extras (not present in source).
    if mode == SyncMode::Mirror {
        // Delete files first, then directories (deepest first) so dirs are empty.
        let mut extra_dirs: Vec<String> = Vec::new();
        for (rel, d) in &dst.entries {
            if src.entries.contains_key(rel) {
                continue;
            }
            if d.is_dir {
                extra_dirs.push(rel.clone());
            } else {
                actions.push(Action {
                    rel: rel.clone(),
                    kind: ActionKind::Delete,
                    direction,
                    size: d.size,
                    detail: "extra on destination (to Trash)".into(),
                });
            }
        }
        // Deepest directories first.
        extra_dirs.sort_by(|a, b| b.len().cmp(&a.len()));
        for rel in extra_dirs {
            actions.push(Action {
                rel,
                kind: ActionKind::DeleteDir,
                direction,
                size: 0,
                detail: "extra directory on destination (to Trash)".into(),
            });
        }
    }

    SyncPlan { mode, actions }
}

/// Build a two-way plan. Requires the previous synced state to avoid guessing
/// deletions. When `prev` is `None`, deletions are never inferred: a file
/// missing on one side is treated as "copy from the side that has it".
pub fn plan_two_way(
    left: &TreeSnapshot,
    right: &TreeSnapshot,
    prev: Option<&TreeSnapshot>,
    opts: &CompareOptions,
) -> SyncPlan {
    let mut actions = Vec::new();
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(left.entries.keys());
    keys.extend(right.entries.keys());

    for rel in keys {
        let l = left.entries.get(rel);
        let r = right.entries.get(rel);
        let p = prev.and_then(|p| p.entries.get(rel));

        match (l, r) {
            (Some(l), Some(r)) => {
                if l.is_symlink || r.is_symlink {
                    continue;
                }
                if l.is_dir && r.is_dir {
                    continue; // dir exists both sides
                }
                if l.is_dir != r.is_dir {
                    // type mismatch -> conflict
                    actions.push(conflict(rel, "type mismatch (file vs directory)"));
                    continue;
                }
                if !files_differ(l, r, opts) {
                    actions.push(skip(rel, l.size));
                    continue;
                }
                // Both present and differ. Decide newer side; if prev known and only
                // one side changed since prev, propagate that side. If both changed -> conflict.
                let l_changed = p.map(|p| files_differ(l, p, opts)).unwrap_or(true);
                let r_changed = p.map(|p| files_differ(r, p, opts)).unwrap_or(true);
                match (l_changed, r_changed) {
                    (true, false) => actions.push(overwrite(rel, l.size, Direction::LeftToRight, "left changed")),
                    (false, true) => actions.push(overwrite(rel, r.size, Direction::RightToLeft, "right changed")),
                    _ => actions.push(conflict(rel, "both sides changed")),
                }
            }
            (Some(l), None) => {
                if l.is_symlink {
                    continue;
                }
                // Present on left, absent on right.
                if p.is_some() {
                    // It existed at last sync and is now gone on the right -> deletion on right.
                    // Two-way propagates deletion by removing from left (to Trash).
                    if l.is_dir {
                        actions.push(delete_dir(rel, Direction::RightToLeft));
                    } else if p.is_some_and(|p| files_differ(l, p, opts)) {
                        actions.push(conflict(rel, "changed on the left, deleted on the right"));
                    } else {
                        actions.push(delete_file(rel, l.size, Direction::RightToLeft));
                    }
                } else if l.is_dir {
                    actions.push(create_dir(rel, Direction::LeftToRight));
                } else {
                    actions.push(copy_new(rel, l.size, Direction::LeftToRight));
                }
            }
            (None, Some(r)) => {
                if r.is_symlink {
                    continue;
                }
                if p.is_some() {
                    if r.is_dir {
                        actions.push(delete_dir(rel, Direction::LeftToRight));
                    } else if p.is_some_and(|p| files_differ(r, p, opts)) {
                        actions.push(conflict(rel, "changed on the right, deleted on the left"));
                    } else {
                        actions.push(delete_file(rel, r.size, Direction::LeftToRight));
                    }
                } else if r.is_dir {
                    actions.push(create_dir(rel, Direction::RightToLeft));
                } else {
                    actions.push(copy_new(rel, r.size, Direction::RightToLeft));
                }
            }
            (None, None) => unreachable!(),
        }
    }

    // A folder may only be deleted when everything still inside it is being
    // deleted too; otherwise new or changed files in it would be lost.
    let keep: BTreeSet<String> = actions
        .iter()
        .filter(|a| !matches!(a.kind, ActionKind::Delete | ActionKind::DeleteDir))
        .flat_map(|a| a.rel.match_indices('/').map(|(i, _)| a.rel[..i].to_string()).collect::<Vec<_>>())
        .collect();
    for a in actions.iter_mut().filter(|a| a.kind == ActionKind::DeleteDir) {
        if keep.contains(&a.rel) {
            *a = create_dir(&a.rel, a.direction.flipped());
        }
    }
    // Deepest folders last-in, first-deleted.
    let (mut del, mut rest): (Vec<_>, Vec<_>) = actions.into_iter().partition(|a| a.kind == ActionKind::DeleteDir);
    del.sort_by(|a, b| b.rel.len().cmp(&a.rel.len()));
    rest.extend(del);
    let actions = rest;

    SyncPlan {
        mode: SyncMode::TwoWay,
        actions,
    }
}

fn conflict(rel: &str, why: &str) -> Action {
    Action { rel: rel.to_string(), kind: ActionKind::Conflict, direction: Direction::LeftToRight, size: 0, detail: why.into() }
}
fn skip(rel: &str, size: u64) -> Action {
    Action { rel: rel.to_string(), kind: ActionKind::Skip, direction: Direction::LeftToRight, size, detail: "identical".into() }
}
fn overwrite(rel: &str, size: u64, dir: Direction, why: &str) -> Action {
    Action { rel: rel.to_string(), kind: ActionKind::Overwrite, direction: dir, size, detail: why.into() }
}
fn copy_new(rel: &str, size: u64, dir: Direction) -> Action {
    Action { rel: rel.to_string(), kind: ActionKind::CopyNew, direction: dir, size, detail: "new file".into() }
}
fn create_dir(rel: &str, dir: Direction) -> Action {
    Action { rel: rel.to_string(), kind: ActionKind::CreateDir, direction: dir, size: 0, detail: "new directory".into() }
}
fn delete_file(rel: &str, size: u64, dir: Direction) -> Action {
    Action { rel: rel.to_string(), kind: ActionKind::Delete, direction: dir, size, detail: "deleted at other side (to Trash)".into() }
}
fn delete_dir(rel: &str, dir: Direction) -> Action {
    Action { rel: rel.to_string(), kind: ActionKind::DeleteDir, direction: dir, size: 0, detail: "deleted at other side (to Trash)".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(rel: &str, size: u64, mtime: i64) -> FileEntry {
        FileEntry { rel: rel.into(), size, mtime, mtime_nanos: 0, is_dir: false, is_symlink: false, hash: None }
    }

    fn snap(root: &str, entries: Vec<FileEntry>) -> TreeSnapshot {
        let mut s = TreeSnapshot::new(root.into());
        for e in entries { s.entries.insert(e.rel.clone(), e); }
        s
    }

    #[test]
    fn one_way_copies_new_and_overwrites_diff_never_deletes() {
        let src = snap("/s", vec![file("new.txt", 10, 100), file("same.txt", 5, 100), file("diff.txt", 20, 200)]);
        let dst = snap("/d", vec![file("same.txt", 5, 100), file("diff.txt", 10, 100), file("extra.txt", 1, 50)]);
        let plan = plan_one_way(&src, &dst, Direction::LeftToRight, SyncMode::OneWayUpdate, &CompareOptions::default());
        assert_eq!(plan.count(ActionKind::CopyNew), 1);
        assert_eq!(plan.count(ActionKind::Overwrite), 1);
        assert_eq!(plan.count(ActionKind::Skip), 1);
        assert_eq!(plan.count(ActionKind::Delete), 0, "one-way must never delete");
    }

    #[test]
    fn mirror_deletes_extras() {
        let src = snap("/s", vec![file("keep.txt", 10, 100)]);
        let dst = snap("/d", vec![file("keep.txt", 10, 100), file("extra.txt", 1, 50)]);
        let plan = plan_one_way(&src, &dst, Direction::LeftToRight, SyncMode::Mirror, &CompareOptions::default());
        assert_eq!(plan.count(ActionKind::Delete), 1);
    }

    #[test]
    fn two_way_no_prev_copies_both_ways() {
        let left = snap("/l", vec![file("onlyleft.txt", 10, 100)]);
        let right = snap("/r", vec![file("onlyright.txt", 20, 100)]);
        let plan = plan_two_way(&left, &right, None, &CompareOptions::default());
        assert_eq!(plan.count(ActionKind::CopyNew), 2);
        assert_eq!(plan.count(ActionKind::Delete), 0, "no prev state -> never delete");
    }

    #[test]
    fn two_way_conflict_when_both_changed() {
        let prev = snap("/p", vec![file("f.txt", 10, 100)]);
        let left = snap("/l", vec![file("f.txt", 11, 200)]);
        let right = snap("/r", vec![file("f.txt", 12, 300)]);
        let plan = plan_two_way(&left, &right, Some(&prev), &CompareOptions::default());
        assert_eq!(plan.count(ActionKind::Conflict), 1);
    }

    #[test]
    fn two_way_propagates_single_side_change() {
        let prev = snap("/p", vec![file("f.txt", 10, 100)]);
        let left = snap("/l", vec![file("f.txt", 11, 200)]); // changed
        let right = snap("/r", vec![file("f.txt", 10, 100)]); // unchanged
        let plan = plan_two_way(&left, &right, Some(&prev), &CompareOptions::default());
        assert_eq!(plan.count(ActionKind::Overwrite), 1);
        let a = plan.actions.iter().find(|a| a.kind == ActionKind::Overwrite).unwrap();
        assert_eq!(a.direction, Direction::LeftToRight);
    }

    fn dir(rel: &str) -> FileEntry {
        FileEntry { rel: rel.into(), size: 0, mtime: 0, mtime_nanos: 0, is_dir: true, is_symlink: false, hash: None }
    }

    #[test]
    fn incomplete_scan_never_plans_deletes() {
        let l = snap("/l", vec![file("a", 1, 1)]);
        let r = snap("/r", vec![file("a", 1, 1), file("b", 1, 1)]);
        let o = CompareOptions::default();
        for m in [SyncMode::Mirror, SyncMode::TwoWay] {
            assert!(plan((&l, false), (&r, true), m, Direction::LeftToRight, None, &o).is_err());
        }
        assert!(plan((&l, false), (&r, true), SyncMode::OneWayUpdate, Direction::LeftToRight, None, &o).is_ok());
    }

    #[test]
    fn delete_versus_change_is_a_conflict() {
        let prev = snap("/p", vec![file("f", 10, 100)]);
        let left = snap("/l", vec![file("f", 11, 200)]);
        let right = snap("/r", vec![]);
        let mut p = plan_two_way(&left, &right, Some(&prev), &CompareOptions::default());
        assert_eq!(p.count(ActionKind::Conflict), 1);
        assert_eq!(p.count(ActionKind::Delete), 0);
        assert!(resolve_conflict(&mut p, 0, Direction::RightToLeft, &left, &right));
        assert_eq!(p.actions[0].kind, ActionKind::Delete);
    }

    #[test]
    fn deleted_folder_keeps_new_files() {
        let prev = snap("/p", vec![dir("d"), file("d/old", 1, 1)]);
        let left = snap("/l", vec![]);
        let right = snap("/r", vec![dir("d"), file("d/old", 1, 1), file("d/new", 2, 2)]);
        let p = plan_two_way(&left, &right, Some(&prev), &CompareOptions::default());
        assert_eq!(p.count(ActionKind::DeleteDir), 0);
        assert_eq!(p.count(ActionKind::Delete), 1);
        assert_eq!(p.count(ActionKind::CopyNew), 1);
    }

    #[test]
    fn failed_copy_is_not_remembered_as_synced() {
        let left = snap("/l", vec![file("ok", 1, 1), file("failed", 1, 1)]);
        let right = snap("/r", vec![file("ok", 1, 1)]);
        let base = synced_base(&left, &right, &CompareOptions::default());
        let p = plan_two_way(&left, &right, Some(&base), &CompareOptions::default());
        assert_eq!(p.count(ActionKind::Delete), 0);
        assert_eq!(p.count(ActionKind::CopyNew), 1);
    }

    #[test]
    fn two_way_propagates_deletion_with_prev() {
        let prev = snap("/p", vec![file("f.txt", 10, 100)]);
        let left = snap("/l", vec![file("f.txt", 10, 100)]);
        let right = snap("/r", vec![]); // deleted on right
        let plan = plan_two_way(&left, &right, Some(&prev), &CompareOptions::default());
        assert_eq!(plan.count(ActionKind::Delete), 1);
    }
}
