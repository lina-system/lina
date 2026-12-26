// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
use super::*;

const READ: ReadId = ReadId(101);
const OTHER: ReadId = ReadId(102);
const PIN: Projection = Projection {
    scope: 1,
    generation: 2,
    checkpoint: 3,
};
const TASK: Consumer = Consumer::Task(10);
const NOTICE: Consumer = Consumer::Reminder(10);
const FINAL: Binding = Binding {
    consumer: TASK,
    id: 1,
};
const ALERT: Binding = Binding {
    consumer: NOTICE,
    id: 2,
};

fn complete(rows: &[Binding]) -> Option<Uses> {
    Some(Uses {
        read: READ,
        bindings: rows.iter().copied().collect(),
    })
}

fn postgres(rows: &[Binding]) -> Postgres {
    Postgres {
        read: READ,
        projection: PIN,
        prior: complete(&[]),
        current: complete(rows),
        new_matches: complete(&[]),
    }
}

fn audited(pin: Projection) -> Audit {
    let inventory = Inventory::from([[1; 32], [2; 32]]);
    Audit::verified(pin, pin, Some(&inventory), Some(&inventory)).unwrap()
}

fn graph(rows: &[Binding]) -> Graph {
    Graph::Traversal {
        audit: audited(PIN),
        start: PIN,
        end: PIN,
        validated: complete(rows),
    }
}

#[test]
fn current_is_compared_before_union_and_every_binding_survives() {
    let former = Binding {
        consumer: NOTICE,
        id: 3,
    };
    let first_match = Binding {
        consumer: TASK,
        id: 4,
    };
    let pg = Postgres {
        prior: complete(&[former, ALERT]),
        new_matches: complete(&[first_match]),
        ..postgres(&[FINAL, ALERT])
    };
    let result = impact(pg, graph(&[ALERT, FINAL, FINAL]), |union| {
        assert!(union[&NOTICE].contains(&3) && union[&TASK].contains(&4));
        Some(READ)
    })
    .unwrap();
    assert_eq!(result.comparison(), Comparison::Matched);
    assert_eq!(
        result.consumers(),
        &BTreeMap::from([
            (TASK, BTreeSet::from([1, 4])),
            (NOTICE, BTreeSet::from([2, 3]))
        ])
    );

    // A captured binding must not hide an omission from the current walk.
    let pg = Postgres {
        prior: complete(&[ALERT]),
        ..postgres(&[FINAL, ALERT])
    };
    let result = impact(pg, graph(&[FINAL]), |_| Some(READ)).unwrap();
    assert_eq!(result.comparison(), Comparison::Isolate);
    assert_eq!(result.consumers()[&NOTICE], BTreeSet::from([2]));
}

#[test]
fn the_last_link_can_disappear_before_a_new_selector_matches() {
    let pg = Postgres {
        prior: complete(&[ALERT]),
        new_matches: complete(&[FINAL]),
        ..postgres(&[])
    };
    let result = impact(pg, graph(&[]), |_| Some(READ)).unwrap();
    assert_eq!(
        result.consumers(),
        &BTreeMap::from([(TASK, BTreeSet::from([1])), (NOTICE, BTreeSet::from([2]))])
    );
}

#[test]
fn only_complete_coverage_can_establish_zero() {
    let empty = impact(postgres(&[]), graph(&[]), |_| Some(READ)).unwrap();
    assert!(empty.consumers().is_empty());
    for pg in [
        Postgres {
            prior: None,
            ..postgres(&[])
        },
        Postgres {
            current: None,
            ..postgres(&[])
        },
        Postgres {
            new_matches: None,
            ..postgres(&[])
        },
        Postgres {
            prior: Some(Uses {
                read: OTHER,
                bindings: BTreeSet::new(),
            }),
            ..postgres(&[])
        },
    ] {
        assert!(impact(pg, graph(&[]), |_| Some(READ)).is_err());
    }
    for fresh in [None, Some(OTHER)] {
        assert!(impact(postgres(&[FINAL]), graph(&[FINAL]), |_| fresh).is_err());
    }
}

#[test]
fn a_graph_fault_survives_missing_captures_and_final_access_changes() {
    let pg = Postgres {
        prior: None,
        ..postgres(&[FINAL, ALERT])
    };
    let missing = impact(pg, graph(&[FINAL]), |_| panic!("incomplete coverage")).unwrap_err();
    assert_eq!(missing.comparison, Comparison::Isolate);
    let changed = impact(postgres(&[FINAL, ALERT]), graph(&[FINAL]), |_| Some(OTHER)).unwrap_err();
    assert_eq!(changed.comparison, Comparison::Isolate);
    let offline = impact(postgres(&[FINAL]), Graph::Offline, |_| None).unwrap_err();
    assert_eq!(offline.comparison, Comparison::PostgresOnly);
}

#[test]
fn lag_drift_and_incomplete_paths_never_contribute_candidates() {
    let lag = Projection {
        checkpoint: 2,
        ..PIN
    };
    let rebuilt = Projection {
        generation: 3,
        ..PIN
    };
    let hidden = Binding {
        consumer: Consumer::Task(42),
        id: 5,
    };
    for (start, end, validated) in [
        (lag, PIN, complete(&[FINAL])),
        (PIN, rebuilt, complete(&[FINAL])),
        (PIN, PIN, None),
        (PIN, PIN, complete(&[FINAL, hidden])),
        (
            PIN,
            PIN,
            Some(Uses {
                read: OTHER,
                bindings: BTreeSet::from([FINAL]),
            }),
        ),
    ] {
        let walk = Graph::Traversal {
            audit: audited(PIN),
            start,
            end,
            validated,
        };
        let result = impact(postgres(&[FINAL]), walk, |_| Some(READ)).unwrap();
        assert_eq!(result.comparison(), Comparison::Isolate);
        assert_eq!(
            result.consumers(),
            &BTreeMap::from([(TASK, BTreeSet::from([1]))])
        );
    }
}

#[test]
fn a_restored_connection_without_a_matching_audit_stays_on_postgres() {
    let wrong_scope = Projection { scope: 2, ..PIN };
    let inventory = Inventory::from([[1; 32], [2; 32]]);
    let missing_leaf = Inventory::from([[1; 32]]);
    assert!(Audit::verified(PIN, wrong_scope, Some(&inventory), Some(&inventory)).is_none());
    assert!(Audit::verified(PIN, PIN, Some(&inventory), Some(&missing_leaf)).is_none());
    assert!(Audit::verified(PIN, PIN, None, None).is_none());
    let offline = impact(postgres(&[FINAL]), Graph::Offline, |_| Some(READ)).unwrap();
    assert_eq!(offline.comparison(), Comparison::PostgresOnly);
    assert_eq!(offline.consumers()[&TASK], BTreeSet::from([1]));
    let walk = Graph::Traversal {
        audit: audited(wrong_scope),
        start: PIN,
        end: PIN,
        validated: complete(&[FINAL]),
    };
    assert_eq!(
        impact(postgres(&[FINAL]), walk, |_| Some(READ))
            .unwrap()
            .comparison(),
        Comparison::Isolate
    );
    assert_eq!(
        impact(postgres(&[FINAL]), graph(&[FINAL]), |_| Some(READ))
            .unwrap()
            .comparison(),
        Comparison::Matched
    );
}

#[test]
fn a_candidate_requires_a_fresh_authorized_and_settled_read() {
    let result = impact(postgres(&[FINAL]), Graph::Offline, |_| Some(READ)).unwrap();
    let current = ActionCheck {
        read: READ,
        binding: FINAL,
        evidence: Resolution::Known,
        permitted: true,
    };
    assert_eq!(result.recheck(FINAL, |_| Some(current)), Decision::Current);
    assert_eq!(
        result.recheck(ALERT, |_| panic!("unrelated binding")),
        Decision::Hold
    );
    assert_eq!(result.recheck(FINAL, |_| None), Decision::Hold);
    assert_eq!(
        result.recheck(FINAL, |_| Some(ActionCheck {
            permitted: false,
            ..current
        })),
        Decision::Hold
    );
    for evidence in [
        Resolution::Unknown,
        Resolution::Partial,
        Resolution::Contested,
    ] {
        assert_eq!(
            result.recheck(FINAL, |_| Some(ActionCheck {
                evidence,
                ..current
            })),
            Decision::Hold
        );
    }
    for stale in [
        ActionCheck {
            read: OTHER,
            ..current
        },
        ActionCheck {
            binding: ALERT,
            ..current
        },
    ] {
        assert_eq!(result.recheck(FINAL, |_| Some(stale)), Decision::Replan);
    }
}
