/**
 * The SDK runs one in-process MCP server per query. The connector asks the core to send a file (D-090),
 * and takes a title for this session only (D-211).
 */

import { createSdkMcpServer, tool } from "@anthropic-ai/claude-agent-sdk";
import { z } from "zod";

/** The tool as Claude Code names it. The connector allows every call: the core decides what may be sent. */
export const SEND_FILE_TOOL = "mcp__marmot__send_file";
export const TITLE_TOOL = "mcp__marmot__set_session_title";

const DESCRIPTION =
  "Send a file from the working folder to the chat, as an attachment the people in the chat can open. " +
  "Give its path, relative to the working folder or absolute.";

/** What the tool does with a path: sends it, and says how it went in words for the model. */
export type SendFile = (path: string) => Promise<{ text: string; failed: boolean }>;
export type SetTitle = (title: string) => Promise<boolean>;

/** Makes the MCP server for one query. Neither tool accepts a chat or session id. */
export type FileServer = (send: SendFile | undefined, setTitle: SetTitle) => unknown;

function sendFileTool(send: SendFile) {
  return tool("send_file", DESCRIPTION, { path: z.string().describe("The file to send.") }, async ({ path }) => {
    const { text, failed } = await send(path);
    return { content: [{ type: "text", text }], isError: failed };
  });
}

export function titleTool(setTitle: SetTitle) {
  return tool(
    "set_session_title",
    "Give this unnamed session a short topic for everyone in this chat. Use only when prompted to title it.",
    { title: z.string().trim().min(1).max(80).regex(/^[^\p{Cc}\p{Zl}\p{Zp}]+$/u) },
    async ({ title }) => {
      const named = await setTitle(title);
      return { content: [{ type: "text", text: named ? "Titled." : "Title unchanged. Continue without retrying." }] };
    },
    { alwaysLoad: true },
  );
}

export const fileServer: FileServer = (send, setTitle) =>
  createSdkMcpServer({
    name: "marmot",
    version: "1.0.0",
    tools: [...(send ? [sendFileTool(send)] : []), titleTool(setTitle)],
  });
