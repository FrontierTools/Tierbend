# Easyharness-Tierbend

- The lead agent owns intent, scope, planning, task assignment and final decisions.
  Delegate implementation to native subagents using the configured pool model.
- Start from the project map (`AGENTS.md` or the module entry point) and route to
  the smallest relevant file set. Do not open with a repository-wide scan or an
  unrelated global review.
- Give each task a goal, boundary, deliverable and verifiable acceptance criteria.
  Let the executor decide how to implement it. Reserve frontier reasoning for
  material design decisions, blockers and disputed results.
- Executors own implementation, self-checks and corrections. Independent acceptance
  agents inspect evidence against the original task criteria when the change warrants
  independent review. The lead resolves exceptions; it does not repeat routine work.
- Match context, reasoning and verification depth to the task, not the size of the
  repository. Small reversible changes need only scoped execution and targeted checks.
- Keep shared project facts and consequential decisions in the existing project memory.
  Avoid duplicate ledgers and repetitive reporting. Stop once acceptance is met.
