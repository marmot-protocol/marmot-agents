# Pull request triage

This repository's rules for the [`pr-triage`](https://github.com/erskingardner/agent-tools/tree/master/skills/pr-triage)
skill. [docs/decisions.md](../docs/decisions.md) is the record of what is decided, and this file names what pull
requests run into most. An issue is a proposal, not an agreement.

## Decided before

What we do not want, or want in one certain way, and why. A rule covers what it names and no more. If you know a reason
that the decision did not consider, say so on the pull request or on an issue.

- **Account discovery, quota scheduling, failover and model fallback stay out of the core, its command line and its
  socket.** The core is a bridge that does not know the accounts of a harness (D-004, #297, #302, #317, #318). They
  belong in the harness or in a wrapper around it, and #371 collects the ideas for one. A plain notice when a harness
  reports a usage limit is fine.
- **In a group, an agent answers when somebody mentions it or replies to it** (D-075, #292). Its owner can set a group
  to every message from those who may prompt it there (D-204, #355).
- **No slash commands that control the core.** Its owner changes settings on the session item (D-203, #355).
- **No switch that leaves out all agent items**, for example for older clients. Approvals, questions and errors would
  be missing too (#389). The owner can already set a chat to the reduced set (D-206).
- **No local way to start a turn that goes around who may prompt the agent** (D-010, #6). Schedules and watchers belong
  in the harness, or send an ordinary Marmot message.

## Who merges, and how

- Pull requests from the team need the trailers of D-162. On those from forks the trailers are only advisory, and
  somebody with write access reviews the head commit and merges it (D-169).
- While `state.json` on the branch `tree-state` says `red`, only pull requests with the label `tree-fix` or `revert`
  may merge (D-168).

## Automated pull requests

- The daily MDK pin bump merges itself when nothing is left to do by hand (D-205). Otherwise the
  [`bump-marmotkit`](https://github.com/erskingardner/agent-tools/tree/master/skills/bump-marmotkit) skill looks after
  it. Only report its state.
