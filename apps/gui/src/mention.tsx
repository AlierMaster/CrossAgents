// `@` in a composer: name who should help (`@CA-Nyx-1`), reference a past session's history
// (attaches a read-only session chip bound to its immutable agent_id), or recruit a model
// (`@claude-haiku-4-5`). Typing `@` opens a menu above the composer; arrows move, Enter or
// Tab picks, Escape closes.

import { useState, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import type { Agent } from "@bindings/Agent";
import type { PluginInfo } from "@bindings/PluginInfo";
import { Avatar, VendorMark, agentTitle, displayName } from "./components";
import { prettyModel, vendorLabel } from "./lib/models";
import { cursorMode, reasoningModels, usesVariantReasoning } from "./lib/reasoning";
import { unusableOf } from "./lib/unusable";
import { isImeEvent } from "./lib/ime";
import { ScopedNameLabel } from "./sessionRef";
import { homeOf, isChat, wsName } from "./workspace";

export type Mention = {
  key: string;
  token: string;
  search: string;
  label: ReactNode;
  sub?: ReactNode;
  icon?: ReactNode;
  group: string;
  /** Why this machine cannot hand work to it: greyed out, unselectable. */
  unusable?: string;
  /** Custom action on pick (removes the `@query` text instead of inserting `@token`). */
  onPick?: () => void;
};

/** Teammates first (by name), then every model a login offers (by id; Cursor's bases). */
export function mentionsFor(agents: Agent[], plugins: PluginInfo[]): Mention[] {
  const mates = agents.map(
    (a): Mention => ({
      key: `a/${a.id}`,
      token: a.name,
      search: `${a.name} ${displayName(a)} ${a.topic ?? ""} ${a.model ?? ""}`.toLowerCase(),
      label: <ScopedNameLabel name={displayName(a)} />,
      sub: `${a.topic || agentTitle(a)} · ${a.model ? prettyModel(a.model) : a.plugin}`,
      icon: <Avatar agent={a} size={16} />,
      group: "点名协作者（派活）",
      unusable: unusableOf(a),
    }),
  );
  const seen = new Set<string>();
  const models = plugins.flatMap((p) =>
    // Variant-reasoning plugins encode mode in the ID: one row per base model, the token still a real variant.
    reasoningModels(p, p.models)
      .filter((m) => !seen.has(m) && !!seen.add(m))
      .map((m): Mention => {
        const base = usesVariantReasoning(p) ? cursorMode(m).base : m;
        const label = vendorLabel(p.name, p);
        return {
          key: `m/${p.name}/${m}`,
          token: m,
          search: `${m} ${prettyModel(base)} ${label}`.toLowerCase(),
          label: `${label} ${prettyModel(base)}`,
          sub: m,
          icon: <VendorMark plugin={p} size={14} />,
          group: "找一个模型来做",
        };
      }),
  );
  return [...mates, ...models];
}

/**
 * Read-only session references across all projects (including archived sessions).
 * Picking one attaches a session reference chip instead of delegating work to that agent.
 */
export function sessionMentionsFor(
  agents: Agent[],
  onPickSession: (agent: Agent) => void,
  excludeId?: string,
): Mention[] {
  const sorted = agents
    .filter((a) => a.id !== excludeId)
    .slice()
    .sort((a, b) => {
      const aArch = a.archived_at ? 1 : 0;
      const bArch = b.archived_at ? 1 : 0;
      if (aArch !== bArch) return aArch - bArch;
      return b.created_at.localeCompare(a.created_at);
    });
  return sorted.map((a): Mention => {
    const project = isChat(a) ? "独立对话" : wsName(homeOf(a));
    const subParts = [a.topic, project, a.archived_at ? "已归档" : undefined].filter(Boolean);
    return {
      key: `ref/${a.id}`,
      token: a.name,
      search: `会话 session ${a.name} ${displayName(a)} ${a.topic ?? ""} ${project} ${a.model ?? ""}`.toLowerCase(),
      label: <ScopedNameLabel name={a.name} />,
      sub: subParts.join(" · ") || (a.model ? prettyModel(a.model) : a.plugin),
      icon: <Avatar agent={a} size={16} />,
      group: "引用会话（读取历史）",
      onPick: () => onPickSession(a),
    };
  });
}

/** Rows the menu shows at most (keeps each group visible when unfiltered). */
const SHOWN = 14;

/**
 * Wires `@` into a textarea: call `sync` from its onChange and onClick, give `onKeyDown` the
 * first look at keys (true: handled), and render `menu` inside the composer box.
 */
export function useMention(ref: RefObject<HTMLTextAreaElement | null>, setValue: (v: string) => void, candidates: Mention[]) {
  const [at, setAt] = useState<{ start: number; query: string }>();
  const [cursor, setCursor] = useState(0);

  const sync = () => {
    const el = ref.current;
    if (!el) return;
    const pos = el.selectionStart ?? el.value.length;
    const m = /(^|\s)@([^\s@]*)$/.exec(el.value.slice(0, pos));
    if (!m) return setAt(undefined);
    const start = pos - m[2].length - 1;
    if (at?.start !== start || at.query !== m[2]) setCursor(0);
    setAt({ start, query: m[2] });
  };

  const q = at?.query.toLowerCase() ?? "";
  let shown: Mention[] = [];
  if (at) {
    if (!q) {
      // Unfiltered: show up to 5 from each group so sessions, teammates and models are all reachable at once.
      const counts = new Map<string, number>();
      for (const c of candidates) {
        const n = counts.get(c.group) ?? 0;
        if (n >= 5) continue;
        counts.set(c.group, n + 1);
        shown.push(c);
        if (shown.length >= SHOWN) break;
      }
    } else {
      shown = candidates.filter((c) => c.search.includes(q) || c.token.toLowerCase().includes(q)).slice(0, SHOWN);
    }
  }
  const open = !!at && shown.length > 0;

  const pick = (c: Mention) => {
    // Unusable entries stay listed so the reason can be read, but cannot be named.
    if (c.unusable) return;
    const el = ref.current;
    if (!el || !at) return;
    const end = at.start + 1 + at.query.length;
    if (c.onPick) {
      const before = el.value.slice(0, at.start);
      const after = el.value.slice(end).replace(/^ /, "");
      const next = before && after && !/\s$/.test(before) ? `${before} ${after}` : before + after;
      const caret = before.length;
      setValue(next);
      setAt(undefined);
      c.onPick();
      requestAnimationFrame(() => {
        el.focus();
        el.setSelectionRange(caret, caret);
      });
      return;
    }
    const before = el.value.slice(0, at.start) + "@" + c.token + " ";
    const next = before + el.value.slice(end).replace(/^ /, "");
    setValue(next);
    setAt(undefined);
    requestAnimationFrame(() => {
      el.focus();
      el.setSelectionRange(before.length, before.length);
    });
  };

  // Arrows and Enter step over what cannot be picked, so the menu never traps on a reason.
  const step = (from: number, delta: number) => {
    for (let n = 1; n <= shown.length; n++) {
      const i = (from + delta * n + shown.length * 2) % shown.length;
      if (!shown[i].unusable) return i;
    }
    return from;
  };
  const active = !shown[cursor] || shown[cursor].unusable ? Math.max(0, shown.findIndex((c) => !c.unusable)) : cursor;

  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>): boolean => {
    if (!open || isImeEvent(e)) return false;
    if (e.key === "ArrowDown") setCursor(step(active, 1));
    else if (e.key === "ArrowUp") setCursor(step(active, -1));
    else if ((e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey) || e.key === "Tab") pick(shown[active]);
    else if (e.key === "Escape") setAt(undefined);
    else return false;
    e.preventDefault();
    e.stopPropagation();
    return true;
  };

  const menu = open ? (
    <div className="menu up left mention-menu" role="listbox" aria-label="引用会话、点名协作者或模型">
      {shown.map((c, i) => (
        <div key={c.key} style={{ display: "contents" }}>
          {(i === 0 || shown[i - 1].group !== c.group) && <div className="menu-head">{c.group}</div>}
          <button
            type="button"
            role="option"
            aria-selected={i === active}
            aria-disabled={c.unusable ? true : undefined}
            disabled={!!c.unusable}
            title={c.unusable}
            className={`menu-item ${i === active ? "cursor" : ""} ${c.unusable ? "disabled" : ""}`}
            onMouseEnter={() => !c.unusable && setCursor(i)}
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => pick(c)}
          >
            {c.icon && <span className="menu-icon">{c.icon}</span>}
            <span className="menu-text">
              <span className="menu-label">{c.label}</span>
              {c.unusable ? (
                <span className="menu-sub ltr" title={c.unusable}>
                  {c.unusable}
                </span>
              ) : (
                c.sub && <span className="menu-sub">{c.sub}</span>
              )}
            </span>
          </button>
        </div>
      ))}
    </div>
  ) : null;

  return { sync, onKeyDown, menu };
}
