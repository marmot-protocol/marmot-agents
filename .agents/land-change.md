# Landing a change in marmot-agents

This repository's rules for the `land-change` skill, under the skill's own step numbers. Where the two differ, this
file wins. [docs/decisions.md](../docs/decisions.md) has the reasons: D-068 for the way of working, D-162 for the
trailers, D-168 for a frozen `master`, and D-169 and D-239 for what CI runs.

On a pull request from the team into `master`, CI compiles no Rust. It checks signatures, trailers, formatting,
scripts, TypeScript, Python and links in about a minute, and the hourly `canary` tests `master` afterwards. So step 2
is the only time the change is tested before it lands. A pull request into any other branch runs the full gate.

## Merge, or stop at a ready PR

If the user did not say, merge (step 7). Stop at the ready PR when they want to read it first, or when it needs an
answer from the project owner on privacy or security. Other questions for the project owner do not hold it up: go with
your recommendation, mark it as provisional, and ask.

## 2. Verify locally

Run everything that applies to what you changed. The Verification section of [AGENTS.md](../AGENTS.md#verification) says
what belongs to which change, and [docs/checks.md](../docs/checks.md) has all the commands. If your machine cannot run a
part of it, give the pull request the label `ci:full` when you open it, and wait for that run too. A label added later
counts only once you run all jobs again.

Even that run leaves out what docs/checks.md says CI does not check, and of the fuzz targets it tries only the seeds. If
one of those applies and you could not do it yourself, say so in the pull request.

## 3. Review locally

**A change to code gets one round**, by the two other models. A decision or a document gets none. This replaces the
skill's "You are done when", and it decides wherever the skill wants another round: after a fix, a conflict, a failed
check or a comment.

- Fix the blockers and the should-fix findings, redo step 2 for what the fix touched, and commit. Fix a minor finding
  if that is cheap. Otherwise put it into the pull request or open an issue.
- Run another round only if what changed since the last one is large or changes the design, or if the user asks for
  one. From there on, the skill's rules for a review that does not converge apply.
- The commit that passed step 2 after the last fix is the **reviewed head**. A later one takes its place in the two
  cases that the skill names: the files are the same, as after the amend below, or the rebase was clean.
- What you write about the review, in the pull request and in your report, names the commit that the reviewers read and
  what you fixed since. Write "merge" only if both of them did.

**Trailers.** Put `Release-Impact:` on the last commit before the round, because both reviewers check it. After the
round, amend the message of that signed commit so that its last block reads:

```text
Local-Checks: <commands you ran>
Local-Review: <seat> + <seat> merge @ <short sha that they read>
Release-Impact: none | patch | minor
```

- Without a review, `Local-Review:` says `exempt (<reason>)`, or `human` if a person reviewed it.
- After the sha there is room for a note. Say there what "merge" leaves out, such as a finding that you fixed without
  a second round.
- `Changelog: <one line>` is for changes that users notice.
- `python3 tools/ci/check_pr_trailers.py --base origin/master --head HEAD` must pass before you push.

## 5. Make it ready

While the branch `tree-state` says `red`, `master` is frozen, and `CI passed` fails for every pull request without the
label `tree-fix` or `revert`. If yours is not the repair, wait until it is `green` and run all jobs again.

## 7. Merge

Right before you merge, look whether `master` is frozen. A check that passed earlier does not know:

```sh
gh api 'repos/{owner}/{repo}/contents/state.json?ref=tree-state' -q .content | base64 -d
```

Leave the message of the squash commit as GitHub makes it. It comes from the commits and carries the trailers to
`master`.

Do not wait for `canary` afterwards. If the change breaks it, a bot opens a revert, or freezes `master` if that does not
help.
