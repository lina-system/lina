//! Worker contract shared by `lina-core` and `lina-node`.
//!
//! This module re-exports only the types, constants, and pure helpers that cross the node
//! boundary, keeping planning, persistence, verification, and session internals out of the node's
//! interface. Keep serialized shapes backward- and forward-compatible across rolling upgrades.

pub use super::{AnsweredBy, ROUND_LIMIT, RunAnswer, answers_file};

pub mod activity {
    pub use crate::goals::activity::{Activity, Line, Number, Phase, SubagentState, privacy};
}

pub mod browser {
    pub use crate::goals::browser_profiles::{Closing, Lease};
}

pub mod check {
    pub use crate::goals::check::{
        Condition, Observation, Reading, Request, Submission, fingerprint, parse_condition,
        summarize,
    };
    pub use crate::goals::recheck::get_public;
}

pub mod delivery {
    pub use crate::goals::delivery::{DIGEST, Key, OUTCOME};
}

pub mod handoff {
    pub use crate::goals::handoff::figures;
}

pub mod kit {
    pub mod steps {
        pub use crate::goals::kit::steps::{MISSING_JOURNAL, StepError, verify};
    }
}

pub mod node_tools {
    pub use crate::goals::node_tools::{
        BASE_URL, Brief, ENGINE, Kind, MODEL, Mode, Proof, SHELL, TOOLS, Tool, UPDATE, VERSION,
        found,
    };
}

pub mod progress {
    pub use crate::goals::progress::{FILE, LIMIT, OVER, TOO_LONG};
}

pub mod recovery {
    pub use crate::goals::recovery::{Cause, REPEATED_READ, ReportCause, classify};
}

pub mod repository {
    pub use crate::goals::branch::{SIGN_IN_REFUSED, carries_sign_in};
}

pub mod resume {
    pub use crate::goals::resume::{
        Assignment, Failure, MAX_UNENCODED_BYTES, Pair, REPORT_LIMIT, Restored, Save, SavedFile,
        allowed, hash, local_name,
    };
}

pub mod run_after {
    pub use crate::goals::run_after::{AfterFile, FOLDER};
}

pub mod run_result {
    pub use crate::goals::run_result::{Outcome, RunResult};
}

pub mod run_skills {
    pub use crate::goals::run_skills::{Skill, SkillFile, Skills};
}

pub mod runtime {
    pub use crate::goals::runtime::{ProtectedVersions, Runtime, setup};
}

pub mod sizing {
    pub use crate::goals::sizing::class_of;

    pub mod capacity {
        pub use crate::goals::sizing::capacity::{
            Live, Pressure, Reservation, WORKSPACE_MIB, Warm, host_share,
        };
    }
}

pub mod worker {
    pub use crate::goals::worker::{Engine, Worker};
}
