// What the plugin imports from OpenClaw's plugin SDK, for test/plugin.test.ts: the builders hand back
// what they are given, so the test reaches the plugin's own adapters, and the runtime calls are not
// there. Nothing here is OpenClaw's.

type Json = Record<string, unknown>;
const absent = (): never => {
  throw new Error("not in the test's stand-in for OpenClaw");
};

export const createChatChannelPlugin = (plugin: Json): Json => plugin;
export const defineChannelPluginEntry = (entry: Json): Json => entry;
export const defineChannelMessageAdapter = (adapter: Json): Json => adapter;
export const hasControlCommand = (text: string): boolean => text.startsWith("/");
export const shouldComputeCommandAuthorized = (text: string): boolean => /(?:^|\s)[/!][a-z]/i.test(text);
export const isAbortRequestText = (text: string): boolean => /^\/?stop$/i.test(text);
/** What tells OpenClaw that nothing of a send went out, and whether it may try again. */
export class PlatformMessageNotDispatchedError extends Error {
  readonly retryable: boolean;
  constructor(message: string, options: { cause: unknown; retryable?: boolean }) {
    super(message, { cause: options.cause });
    this.retryable = options.retryable !== false;
  }
}
export const resolveApprovalOverGateway = absent;
/** OpenClaw takes every answer to a question, and tells the channel that the question is over before it gives back. */
const ends = new Map<unknown, (statusLine: string) => void>();
export const questionGatewayRuntime = {
  resolveOption: async ({ questionId, optionValue }: Json): Promise<Json> => {
    ends.get(questionId)?.(`Answered: ${optionValue}`);
    return { status: "answered", questionId: "colour", optionValue };
  },
  registerChannelDelivery: ({ questionId, finalize }: { questionId: string; finalize: (statusLine: string) => void }): void =>
    void ends.set(questionId, finalize),
};
/** Every session asked for here is a helper that one chat started. The chat c-2 has switched to another model, and OpenClaw
 * marks the session of a webhook's run. */
export const getSessionEntryAsync = async ({ sessionKey }: Json): Promise<Json> => ({
  spawnedBy: "agent:main:marmot:group:c-1",
  ...(String(sessionKey).endsWith(":c-2") && { modelOverride: "m2" }),
  ...(sessionKey === "agent:main:cron:webhook" && { hookExternalContentSource: "webhook" }),
});
/** One command, whose choices say for what they were asked. */
export const listChatCommands = (): Json[] => [{ key: "think", textAliases: ["/think"], args: [{ name: "level", choices: () => [] }] }];
export const resolveCommandArgChoices = (p: Json): unknown[] => [p["provider"], p["model"], p["agentRuntime"], p["catalog"]];
export const resolveSessionModelRef = (_cfg: unknown, entry: Json, agentId: string): Json => ({ provider: "p", model: entry["modelOverride"] ?? `the model of ${agentId}` });
export const resolveEffectiveAgentRuntime = (p: Json): string => `what runs ${p["modelId"]} in ${p["sessionKey"]}`;
export const loadPreparedModelCatalog = async (p: Json): Promise<unknown> => `the models in ${p["agentDir"]}`;
export const resolveAgentDir = (_cfg: unknown, agentId: string): string => `/agents/${agentId}`;
export const buildModelsProviderData = absent;
export const resolveAgentWorkspaceDir = (_cfg: unknown, agentId: string): string => `/workspaces/${agentId}`;
export const resolveDefaultAgentId = (): string => "main";
export const saveMediaBuffer = async (
  _buffer: Buffer,
  contentType?: string,
  _subdir?: string,
  _maxBytes?: number,
  originalFilename?: string,
): Promise<{ path: string; contentType?: string }> => ({
  path: `/state/.openclaw/media/inbound/${originalFilename || "attachment"}`,
  contentType,
});
