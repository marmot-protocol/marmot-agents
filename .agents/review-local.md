# Reviewing a marmot-agents change

This repository's rules for the `review-local` skill. The author reads them, and each reviewer gets this file as it is
at the merge-base.

- **How many rounds** is in step 3 of [land-change.md](land-change.md): one, unless the fix is large.
- **Check `Release-Impact:` on the last commit** (D-162 in [docs/decisions.md](../docs/decisions.md)). These are
  should-fix findings: a feature that users notice, or a breaking change to the socket or the command line, marked
  `none` or `patch`; and an internal change, or one to documents only, marked `minor`.
