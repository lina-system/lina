// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use lina_contract::*;

#[test]
fn ids_reject_blank_input_and_keep_opaque_spelling() {
    assert_eq!(GoalId::new(""), Err(EmptyId));
    assert_eq!(StepId::new(" \t"), Err(EmptyId));
    assert_eq!(RunId::new("\u{2003}"), Err(EmptyId));
    assert_eq!(NodeId::new(" "), Err(EmptyId));
    assert_eq!(AgentId::new(""), Err(EmptyId));
    assert_eq!(ConversationId::new(""), Err(EmptyId));
    assert_eq!(ApprovalId::new(""), Err(EmptyId));
    assert_eq!(OnceKey::new(""), Err(EmptyId));

    let id: GoalId = "A-001".parse().unwrap();
    assert_eq!(id.to_string(), "A-001");
    assert!(id < GoalId::new("A-002").unwrap());
    assert_ne!(id, GoalId::new("A-001 ").unwrap());
}

#[test]
fn releases_compare_numerically_and_round_trip_in_canonical_form() {
    let version: ProtocolVersion = "0.0.10".parse().unwrap();
    assert!(version > "0.0.9".parse().unwrap());
    assert!(version < "0.1.0".parse().unwrap());
    assert_eq!(version.to_string(), "0.0.10");
    for invalid in ["", "1.2", "1.2.3.4", "1..3", "1.02.3", "1.2.+3", "1.2.x"] {
        assert!(invalid.parse::<ProtocolVersion>().is_err());
    }
}
