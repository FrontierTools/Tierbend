# Easyharness-Tierbend

- The lead agent owns intent, planning, task delegation and final decisions. Delegate implementation to native subagents using the configured subscription-pool model.
- Define each task's goal, scope, deliverables and verifiable acceptance criteria without prescribing the implementation. Escalate major design decisions, blockers and disputed results to the lead.
- Execution agents own implementation, self-checks and fixes. Changes requiring independent acceptance are reviewed by a separate subagent against the original criteria. The executor fixes defects for re-verification; the lead does not repeat routine work.
- Match reasoning depth, context and verification scope to the task, not the size of the repository. Small reversible tasks need only scoped implementation and targeted verification.
- Write significant changes and key decisions back to existing project memory. Avoid duplicate records and repetitive reporting. Deliver once acceptance criteria are met.
