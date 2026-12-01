// Sessions, the event feed, approvals, live streams, kanban cards.

import type { AgentConfig } from './agents.ts';

export type SessionStatus = 'idle' | 'running' | 'waiting' | 'error';

export interface Session {
  id: string;
  /**
   * A session has exactly one scope: a project (projectId), a group (groupId) or
   * a plain chat (both null, an Inbox folder as cwd).
   */
  projectId: string | null;
  groupId: string | null;
  workspaceId: string | null;
  cardId: string | null;
  title: string;
  agent: AgentConfig;
  agentSessionId: string | null;
  /** Working folder of a plain chat (Inbox). null for project sessions. */
  cwd: string | null;
  status: SessionStatus;
  /** Moved to the archive (hidden from the session lists); null — active. */
  archivedAt: string | null;
  createdAt: string;
  updatedAt: string;
}

/**
 * A file attached to a message (pasted, dropped or picked). Stored next to the session's
 * working folder (`.hub/attachments/<session id>/`), so the agent can open it with its own tools; images
 * also go to the model directly when the agent supports them.
 */
export interface Attachment {
  /** File name in the attachments folder (unique). */
  id: string;
  /** Original file name. */
  name: string;
  mime: string;
  size: number;
  /** Absolute path on the server (what the agent is told). */
  path: string;
}

export type ToolStatus = 'running' | 'ok' | 'error' | 'denied';
export type ApprovalStatus = 'pending' | 'allowed' | 'denied' | 'expired';

export interface AskQuestion {
  question: string;
  header?: string;
  multiSelect?: boolean;
  options: { label: string; description?: string }[];
}

interface EventBase {
  /** Stable event key within the session (for upsert). */
  uid: string;
  seq: number;
  ts: string;
}

export type HubEvent = EventBase &
  (
    | { kind: 'user'; text: string; attachments?: Attachment[] }
    | { kind: 'text'; text: string; streaming?: boolean }
    | { kind: 'thinking'; text: string }
    | {
        kind: 'tool';
        toolId: string;
        name: string;
        input: unknown;
        status: ToolStatus;
        output?: string;
      }
    | {
        kind: 'approval';
        requestId: string;
        toolName: string;
        input: unknown;
        status: ApprovalStatus;
        /** For AskUserQuestion — questions with options. */
        questions?: AskQuestion[];
        answers?: Record<string, string>;
        reason?: string;
        /** A change to the hub asked for through the hub MCP (`hub_*` tools), not a tool of the agent. */
        hub?: HubActionInfo;
      }
    | { kind: 'notice'; level: 'info' | 'error'; text: string }
    | {
        kind: 'result';
        ok: boolean;
        /** The turn was interrupted (Stop or hub restart) rather than failing with an error. */
        stopped?: boolean;
        durationMs?: number;
        /**
         * How the turn was paid for: subscription — by subscription (no money is charged,
         * costUsd is just an estimate at API prices and isn't shown); api — by API key.
         */
        billing?: 'subscription' | 'api';
        costUsd?: number;
        /** Subscription limit usage, if the agent reported it. */
        limit?: { window: string; utilization: number };
        model?: string;
      }
  );

/** What the agent showed next to the chat (the open_pane MCP tool). */
export interface Pane {
  kind: 'url' | 'file' | 'diff';
  /** URL or file path (absolute or relative to the session folder). */
  target: string;
  title?: string;
  at: string;
}

/** Session SSE stream messages. */
export type SessionStreamMsg =
  | { type: 'snapshot'; session: Session; events: HubEvent[]; pane?: Pane | null }
  | { type: 'pane'; pane: Pane | null }
  | { type: 'event'; event: HubEvent }
  | { type: 'session'; session: Session };

/** Global SSE stream messages (for lists). */
export type GlobalStreamMsg = { type: 'session'; session: Session } | { type: 'session-deleted'; id: string };

export interface ApprovalDecision {
  decision: 'allow' | 'deny';
  reason?: string;
  answers?: Record<string, string>;
  /** A hub change: allow this kind of change without asking for the rest of the session. */
  remember?: boolean;
  /** A hub change: the values of its fields, by name. */
  values?: Record<string, string>;
}

/** What an agent asks to change in the hub, as the approval card shows it. */
export interface HubActionInfo {
  /** The kind of change (`ssh.bind`, `project.update`…): "remember" allows this kind of change to the same thing for the session. */
  action: string;
  /** One line: what happens. */
  title: string;
  /** The details, one per line (values of secrets are never among them). */
  lines: string[];
  /** Allowed without a question: the same kind was allowed "for this session" before. */
  remembered?: boolean;
  /** Values the person fills in on the card (a token for an MCP server); they go with the answer, never into the feed. */
  fields?: HubActionField[];
  /** What is written, in full (or its diff against what is there now): folded on the card, opened to read. */
  details?: HubActionDetail[];
  /** Always asked: "for this session" is not offered (the change gives agents more than they have, or writes what they all read). */
  once?: boolean;
}

/** A longer text of a hub change: the whole text, or a diff (lines starting with `+`, `-`, a space, or `@@`). */
export interface HubActionDetail {
  label: string;
  text: string;
  diff?: boolean;
}

export interface HubActionField {
  name: string;
  description: string;
  /** Typed into a masked field. */
  secret: boolean;
  required: boolean;
  /** A starting value (never for a secret). */
  value?: string;
  /** For an MCP server: a variable (the default) or a header. */
  kind?: 'env' | 'header';
}

/** `POST /sessions/:id/hub`: a hub MCP tool call. */
export interface HubToolCall {
  tool: string;
  args?: Record<string, unknown>;
}

/** The answer to a hub tool call: its text, or a change waiting for the person (poll `GET /sessions/:id/hub/:requestId`). */
export interface HubToolResult {
  text?: string;
  isError?: boolean;
  /** The change waits for an answer in the feed. */
  pending?: string;
}

export type CardColumn = 'todo' | 'doing' | 'review' | 'done';

export interface Card {
  id: string;
  projectId: string;
  title: string;
  description: string;
  column: CardColumn;
  position: number;
  sessionId: string | null;
  createdAt: string;
  updatedAt: string;
}
