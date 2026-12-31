export type SettingsTabIconId =
  | "general"
  | "features"
  | "runtime"
  | "models"
  | "skills"
  | "mcp"
  | "websearch"
  | "remote"
  | "kanban"
  | "tags"
  | "flags";

const BASE = {
  viewBox: "0 0 16 16",
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 1.4,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
  "aria-hidden": true as const,
};

export function SettingsTabIcon({
  tabId,
  className = "h-4 w-4 shrink-0",
}: {
  tabId: SettingsTabIconId;
  className?: string;
}) {
  switch (tabId) {
    case "general":
      return (
        <svg {...BASE} className={className}>
          <path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" />
          <circle cx="5.5" cy="4.5" r="1.3" fill="currentColor" />
          <circle cx="10.5" cy="8" r="1.3" fill="currentColor" />
          <circle cx="6.5" cy="11.5" r="1.3" fill="currentColor" />
        </svg>
      );
    case "features":
      return (
        <svg {...BASE} className={className}>
          <path d="M8 2l1.6 3.7L13.5 7l-3.9 1.3L8 12l-1.6-3.7L2.5 7l3.9-1.3L8 2z" />
        </svg>
      );
    case "runtime":
      return (
        <svg {...BASE} className={className}>
          <rect x="2" y="2.5" width="12" height="11" rx="2" />
          <path d="M5 6.5l2 1.5-2 1.5M8.5 9.5h2.5" />
        </svg>
      );
    case "models":
      return (
        <svg {...BASE} className={className}>
          <rect x="4.5" y="4.5" width="7" height="7" rx="1.2" />
          <path d="M6.5 2v2.5M9.5 2v2.5M6.5 11.5V14M9.5 11.5V14M2 6.5h2.5M2 9.5h2.5M11.5 6.5H14M11.5 9.5H14" />
        </svg>
      );
    case "skills":
      return (
        <svg {...BASE} className={className}>
          <path d="M3 3.2A1.2 1.2 0 0 1 4.2 2H13v10.5H4.2A1.2 1.2 0 0 0 3 13.7V3.2z" />
          <path d="M3 12.5A1.2 1.2 0 0 1 4.2 11.3H13" />
          <path d="M6 5.5h4.5" />
        </svg>
      );
    case "mcp":
      return (
        <svg {...BASE} className={className}>
          <path d="M6 2.5v3M10 2.5v3M4.5 5.5h7v2a3.5 3.5 0 0 1-7 0v-2zM8 11v2.5" />
        </svg>
      );
    case "websearch":
      return (
        <svg {...BASE} className={className}>
          <circle cx="8" cy="8" r="5.5" />
          <path d="M2.8 8h10.4M8 2.5c1.6 1.5 2.4 3.4 2.4 5.5S9.6 12 8 13.5C6.4 12 5.6 10.1 5.6 8S6.4 4 8 2.5z" />
        </svg>
      );
    case "remote":
      return (
        <svg {...BASE} className={className}>
          <rect x="2.2" y="2.5" width="11.6" height="4.2" rx="1.2" />
          <rect x="2.2" y="9.3" width="11.6" height="4.2" rx="1.2" />
          <circle cx="4.8" cy="4.6" r="0.6" fill="currentColor" />
          <circle cx="4.8" cy="11.4" r="0.6" fill="currentColor" />
        </svg>
      );
    case "kanban":
      return (
        <svg {...BASE} className={className}>
          <rect x="2.2" y="2.5" width="3.2" height="11" rx="0.9" />
          <rect x="6.4" y="2.5" width="3.2" height="7.5" rx="0.9" />
          <rect x="10.6" y="2.5" width="3.2" height="9.2" rx="0.9" />
        </svg>
      );
    case "tags":
      return (
        <svg {...BASE} className={className}>
          <path d="M2.5 8.2V3.5a1 1 0 0 1 1-1h4.7l5.3 5.3a1 1 0 0 1 0 1.4l-4.3 4.3a1 1 0 0 1-1.4 0L2.5 8.2z" />
          <circle cx="5.6" cy="5.6" r="0.8" fill="currentColor" />
        </svg>
      );
    case "flags":
      return (
        <svg {...BASE} className={className}>
          <path d="M3.5 2.5v11M3.5 3h8.5l-1.5 2.8L12 8.5H3.5" />
        </svg>
      );
  }
}

export function CloseIcon({ className = "h-4 w-4" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <path d="M4 4l8 8M12 4l-8 8" />
    </svg>
  );
}

export function PlusIcon({ className = "h-3.5 w-3.5" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <path d="M8 3.2v9.6M3.2 8h9.6" />
    </svg>
  );
}

export function ServerIcon({ className = "h-4 w-4" }: { className?: string }) {
  return <SettingsTabIcon tabId="remote" className={className} />;
}

export function DeviceIcon({ className = "h-4 w-4" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <rect x="4.5" y="2" width="7" height="12" rx="1.4" />
      <path d="M7.2 11.5h1.6" />
    </svg>
  );
}

export function QrPlaceholderIcon({ className = "h-7 w-7" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <rect x="2.5" y="2.5" width="4.2" height="4.2" rx="0.6" />
      <rect x="9.3" y="2.5" width="4.2" height="4.2" rx="0.6" />
      <rect x="2.5" y="9.3" width="4.2" height="4.2" rx="0.6" />
      <path d="M9.5 9.5h1.5v1.5H9.5zM12 12h1.5v1.5H12zM12 9.5h1.5M9.5 12h1.5" />
    </svg>
  );
}

export function LinkIcon({ className = "h-5 w-5" }: { className?: string }) {
  return (
    <svg {...BASE} className={className}>
      <path d="M6.5 9.5l3-3M5.3 11.8l-1.1 1.1a2.2 2.2 0 1 1-3.1-3.1l1.8-1.8a2.2 2.2 0 0 1 3.1 0M10.7 4.2l1.1-1.1a2.2 2.2 0 1 1 3.1 3.1l-1.8 1.8a2.2 2.2 0 0 1-3.1 0" />
    </svg>
  );
}
