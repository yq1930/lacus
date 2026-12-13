//! Repeat as a native plugin ([Repeat](../../../docs/design/plugins/Repeat.md)):
//! the operator's `/loop`, a prompt that runs again on a schedule while Lacus
//! is open. The Session part writes the change inputs and gives the model
//! `schedule_wakeup`; the branch part folds the branch's facts, keeps the
//! Session loaded while a loop runs, and writes each run when it is due.
//!
//! The plugin is named Repeat because Loop is the agent loop's part.

mod branch;
mod fold;
mod session;
mod text;

pub use branch::RepeatLoop;

use lacus_agent_runtime::{AgentBuilder, BRANCH_GROUP, Feature};

/// The name of Repeat's Session part.
pub const SESSION_PART: &str = "RepeatSession";
/// The name of Repeat's branch part.
pub const BRANCH_PART: &str = "RepeatBranch";

/// Installs Repeat: the name of its branch service and its two parts.
pub fn install(builder: &mut AgentBuilder) {
    lacus_agent_runtime::names::register::<RepeatLoop>(builder.catalog_mut(), Some(BRANCH_GROUP));
    builder.require_feature(
        Feature::new("Repeat")
            .session(SESSION_PART, |names| {
                Ok(Box::new(session::RepeatSession::new(names)?))
            })
            .branch(BRANCH_PART, |names| {
                Ok(Box::new(branch::RepeatBranch::new(names)?))
            }),
    );
}
