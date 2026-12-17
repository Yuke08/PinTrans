import React from "react";

interface ReleaseNotesViewProps {
  content: string;
  emptyText: string;
  onOpenUrl: (url: string) => void;
}

function renderInline(text: string, onOpenUrl: (url: string) => void): React.ReactNode[] {
  const nodes: React.ReactNode[] = [];
  // Matches markdown links [label](url), inline code `code`, bold **text**, or bare https:// URLs
  const tokenRe = /(\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)|`([^`]+)`|\*\*([^*]+)\*\*|(https?:\/\/[^\s<>)]+))/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  let key = 0;

  while ((match = tokenRe.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }

    if (match[2] && match[3]) {
      const url = match[3];
      nodes.push(
        <button
          key={`link-${key++}`}
          type="button"
          onClick={() => onOpenUrl(url)}
          className="cursor-pointer underline decoration-[var(--accent-border)] underline-offset-2 hover:opacity-80"
          style={{ color: "var(--accent)" }}
        >
          {match[2]}
        </button>
      );
    } else if (match[4]) {
      nodes.push(
        <code
          key={`code-${key++}`}
          className="mono rounded-[4px] border px-1 py-0.5 text-[11px]"
          style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
        >
          {match[4]}
        </code>
      );
    } else if (match[5]) {
      nodes.push(
        <strong key={`bold-${key++}`} className="font-semibold text-[var(--fg-primary)]">
          {match[5]}
        </strong>
      );
    } else if (match[6]) {
      const url = match[6].replace(/[.,;:!?]+$/, "");
      const trailing = match[6].slice(url.length);
      nodes.push(
        <button
          key={`url-${key++}`}
          type="button"
          onClick={() => onOpenUrl(url)}
          className="cursor-pointer break-all text-left underline decoration-[var(--accent-border)] underline-offset-2 hover:opacity-80"
          style={{ color: "var(--accent)" }}
        >
          {url}
        </button>
      );
      if (trailing) nodes.push(trailing);
    }

    lastIndex = tokenRe.lastIndex;
  }

  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }
  return nodes;
}

export const ReleaseNotesView: React.FC<ReleaseNotesViewProps> = ({
  content,
  emptyText,
  onOpenUrl,
}) => {
  const trimmed = content.trim();
  if (!trimmed) {
    return <p className="m-0 text-[12px] text-[var(--fg-tertiary)]">{emptyText}</p>;
  }

  const lines = trimmed.split(/\r?\n/);
  const blocks: React.ReactNode[] = [];
  let listItems: string[] = [];
  let key = 0;

  const flushList = () => {
    if (listItems.length === 0) return;
    const items = listItems;
    listItems = [];
    blocks.push(
      <ul key={`ul-${key++}`} className="my-1 flex list-disc flex-col gap-1 pl-4.5">
        {items.map((item, idx) => (
          <li key={idx} className="text-[12px] leading-relaxed text-[var(--fg-secondary)]">
            {renderInline(item, onOpenUrl)}
          </li>
        ))}
      </ul>
    );
  };

  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (!line) {
      flushList();
      continue;
    }

    const headingMatch = /^(#{1,4})\s+(.+)$/.exec(line);
    if (headingMatch) {
      flushList();
      blocks.push(
        <div
          key={`h-${key++}`}
          className="mt-2 first:mt-0 text-[12.5px] font-semibold text-[var(--fg-primary)]"
        >
          {renderInline(headingMatch[2], onOpenUrl)}
        </div>
      );
      continue;
    }

    const bulletMatch = /^[-*•]\s+(.+)$/.exec(line);
    if (bulletMatch) {
      listItems.push(bulletMatch[1]);
      continue;
    }

    flushList();
    blocks.push(
      <p key={`p-${key++}`} className="my-1 text-[12px] leading-relaxed text-[var(--fg-secondary)]">
        {renderInline(line, onOpenUrl)}
      </p>
    );
  }
  flushList();

  return <div className="flex flex-col gap-0.5 select-text">{blocks}</div>;
};
