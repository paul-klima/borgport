//! Retention for `cleanup` (pure; applied per machine).
//!
//! Regular versions: everything younger than `all_days`; then the newest per
//! day within `daily_days`, per week within `weekly_weeks`, per month within
//! `monthly_months` (a machine's newest regular and newest parked version are
//! always kept). Safety versions: the newest `safety_min`, plus any younger
//! than `safety_days`. Protected versions (each machine's latest, every
//! workspace base, undo targets) are never deleted.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::config::Keep;
use crate::meta::{Version, VersionKind};

const DAY: i64 = 86_400;

/// Sequence numbers to delete.
pub fn to_delete(
    versions: &[Version],
    keep: &Keep,
    protected: &BTreeSet<u32>,
    now: i64,
) -> Vec<u32> {
    let mut by_machine: BTreeMap<&str, Vec<&Version>> = BTreeMap::new();
    for v in versions {
        by_machine.entry(v.machine.as_str()).or_default().push(v);
    }
    let mut keep_set: HashSet<u32> = protected.iter().copied().collect();
    for list in by_machine.values() {
        let mut saves: Vec<&Version> = list
            .iter()
            .copied()
            .filter(|v| v.kind != VersionKind::Safety)
            .collect();
        let mut safety: Vec<&Version> = list
            .iter()
            .copied()
            .filter(|v| v.kind == VersionKind::Safety)
            .collect();
        saves.sort_by_key(|v| std::cmp::Reverse((v.time, v.seq)));
        safety.sort_by_key(|v| std::cmp::Reverse((v.time, v.seq)));

        // A machine's newest regular version, and its newest parked one
        // (often the only copy of work set aside by `get --save-first`).
        for kind in [VersionKind::Save, VersionKind::Parked] {
            if let Some(newest) = saves.iter().find(|v| v.kind == kind) {
                keep_set.insert(newest.seq);
            }
        }
        let mut days = HashSet::new();
        let mut weeks = HashSet::new();
        let mut months = HashSet::new();
        for v in &saves {
            let age = now - v.time;
            let day = v.time.div_euclid(DAY);
            if age < keep.all_days as i64 * DAY {
                keep_set.insert(v.seq);
            } else if age < keep.daily_days as i64 * DAY {
                if days.insert(day) {
                    keep_set.insert(v.seq);
                }
            } else if age < keep.weekly_weeks as i64 * 7 * DAY {
                if weeks.insert(day.div_euclid(7)) {
                    keep_set.insert(v.seq);
                }
            } else if age < keep.monthly_months as i64 * 31 * DAY {
                let (y, m, _) = crate::output::civil(day);
                if months.insert((y, m)) {
                    keep_set.insert(v.seq);
                }
            }
        }
        for (i, v) in safety.iter().enumerate() {
            if i < keep.safety_min as usize || now - v.time < keep.safety_days as i64 * DAY {
                keep_set.insert(v.seq);
            }
        }
    }
    let mut out: Vec<u32> = versions
        .iter()
        .map(|v| v.seq)
        .filter(|s| !keep_set.contains(s))
        .collect();
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(seq: u32, machine: &str, days_ago: f64, kind: VersionKind, now: i64) -> Version {
        Version {
            seq,
            archive: format!("v{seq}"),
            machine: machine.into(),
            kind,
            parent: None,
            message: None,
            time: now - (days_ago * DAY as f64) as i64,
            files: 0,
            bytes: 0,
            added: 0,
            changed: 0,
            removed: 0,
            tool: String::new(),
        }
    }

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn recent_kept_old_thinned_per_machine() {
        let k = Keep::default();
        let vs = vec![
            // machine a: 3 versions on the same day 10 days ago → keep 1
            v(1, "a", 10.1, VersionKind::Save, NOW),
            v(2, "a", 10.2, VersionKind::Save, NOW),
            v(3, "a", 10.3, VersionKind::Save, NOW),
            v(4, "a", 1.0, VersionKind::Save, NOW),
            v(5, "a", 1.5, VersionKind::Save, NOW),
            // machine b: a single very old version is its newest → kept
            v(6, "b", 2000.0, VersionKind::Save, NOW),
        ];
        let del = to_delete(&vs, &k, &BTreeSet::new(), NOW);
        assert_eq!(
            del.len(),
            2,
            "two of the three same-day versions go: {del:?}"
        );
        assert!(!del.contains(&1), "newest of that day kept");
        assert!(!del.contains(&4) && !del.contains(&5) && !del.contains(&6));
    }

    #[test]
    fn protected_and_safety_rules() {
        let k = Keep::default();
        let mut vs = vec![
            v(1, "a", 3000.0, VersionKind::Save, NOW),
            v(2, "a", 2900.0, VersionKind::Save, NOW),
            v(3, "a", 1.0, VersionKind::Save, NOW),
        ];
        for i in 0..5 {
            vs.push(v(10 + i, "a", 100.0 + i as f64, VersionKind::Safety, NOW));
        }
        let prot: BTreeSet<u32> = [1].into();
        let del = to_delete(&vs, &k, &prot, NOW);
        assert!(!del.contains(&1), "protected");
        assert!(del.contains(&2), "expired");
        // 5 old safety versions: newest 3 kept (10,11,12 are newest: least days ago)
        assert!(!del.contains(&10) && !del.contains(&11) && !del.contains(&12));
        assert!(del.contains(&13) && del.contains(&14));
    }

    #[test]
    fn prefix_named_machines_are_independent() {
        let k = Keep::default();
        let vs = vec![
            v(1, "pc", 500.0, VersionKind::Save, NOW),
            v(2, "pc-2", 1.0, VersionKind::Save, NOW),
        ];
        assert!(to_delete(&vs, &k, &BTreeSet::new(), NOW).is_empty());
    }
}
