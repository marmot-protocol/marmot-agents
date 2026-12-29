# @marmot-protocol/white-noise-pi

Pi setup package from [marmot-protocol/marmot-agents](https://github.com/marmot-protocol/marmot-agents), in `packages/pi-setup`.

Run `/skill:white-noise-setup` in Pi when you are ready to plan connector setup. The package supplies instructions. Connector installation begins only after you approve its plan.

## What the skill does

When you run `/skill:white-noise-setup` on Pi, the skill uses the [marmot-agents install guide](https://raw.githubusercontent.com/marmot-protocol/marmot-agents/canary/INSTALL.md). Pi runs only read-only checks until you approve an exact setup plan, including any privilege or settings changes.

## Local install for contributors

Run this from the root of your marmot-agents checkout:

```
pi install ./packages/pi-setup
```

To remove it later, run this from the same directory:

```
pi remove ./packages/pi-setup
```

## Manual install

If you prefer a manual install, follow the [manual install guide](https://github.com/marmot-protocol/marmot-agents/blob/canary/README.md#installing-an-agent).

## Approvals and Pi RPC

Approving installation is separate from how Pi RPC works. Pi RPC does not offer per-tool approvals.
