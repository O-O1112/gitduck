import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

interface RepoSummary {
  name: string;
  private: boolean;
  default_branch: string;
}

interface SyncEvent {
  timestamp: string;
  kind: "info" | "success" | "warning" | "error";
  message: string;
}

interface StateSnapshot {
  account_login: string | null;
  repo_count: number;
  repos: RepoSummary[];
  mounted: boolean;
  drive: string;
  flat_mode: boolean;
  pending_count: number;
  winfsp_installed: boolean;
  available_drives: string[];
  events: SyncEvent[];
}

const PREF_EDITION = "gitduck.edition";
const PREF_DRIVE = "gitduck.drive";
const PREF_FLAT = "gitduck.flatMode";

function DuckMark() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <circle cx="12" cy="11" r="6" fill="currentColor" opacity="0.95" />
      <path d="M17 11.5l4-1.5-1.2 3.2L17 12.8z" fill="currentColor" opacity="0.7" />
      <circle cx="13.8" cy="9.6" r="1.1" fill="#0B101B" opacity="0.85" />
    </svg>
  );
}

function FolderIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z" />
    </svg>
  );
}

function LockIcon() {
  return (
    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <rect width="18" height="11" x="3" y="11" rx="2" ry="2" />
      <path d="M7 11V7a5 5 0 0 1 10 0v4" />
    </svg>
  );
}

function DriveIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <line x1="22" x2="2" y1="12" y2="12" />
      <path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z" />
      <line x1="6" x2="6.01" y1="16" y2="16" />
      <line x1="10" x2="10.01" y1="16" y2="16" />
    </svg>
  );
}

function ExternalIcon() {
  return (
    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <path d="M15 3h6v6" />
      <path d="M10 14 21 3" />
      <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" />
    </svg>
  );
}

export default function App() {
  const [edition, setEdition] = useState<"night-ops" | "focus">(() => {
    const saved = localStorage.getItem(PREF_EDITION);
    return saved === "focus" ? "focus" : "night-ops";
  });
  const [drive, setDrive] = useState<string>(
    () => localStorage.getItem(PREF_DRIVE) || "U:"
  );
  const [flatMode, setFlatMode] = useState<boolean>(() => {
    const saved = localStorage.getItem(PREF_FLAT);
    return saved === null ? true : saved === "true";
  });

  const [state, setState] = useState<StateSnapshot | null>(null);
  const [newRepo, setNewRepo] = useState("");
  const [repoFilter, setRepoFilter] = useState("");
  const [busy, setBusy] = useState(false);
  const autoMountedRef = useRef(false);
  const logEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    document.documentElement.setAttribute("data-sg-edition", edition);
    localStorage.setItem(PREF_EDITION, edition);
  }, [edition]);

  useEffect(() => {
    localStorage.setItem(PREF_DRIVE, drive);
  }, [drive]);

  useEffect(() => {
    localStorage.setItem(PREF_FLAT, String(flatMode));
  }, [flatMode]);

  useEffect(() => {
    let active = true;
    const poll = async () => {
      try {
        const snap = await invoke<StateSnapshot>("get_state");
        if (!active) return;
        setState(snap);

        if (!autoMountedRef.current && snap.account_login) {
          autoMountedRef.current = true;
          const preferred = snap.available_drives.includes(drive)
            ? drive
            : snap.available_drives[0] || "U:";
          setDrive(preferred);
          if (!snap.mounted && snap.winfsp_installed) {
            const mountedSnap = await invoke<StateSnapshot>("mount_drive", {
              drive: preferred,
              flatMode,
            });
            if (active) setState(mountedSnap);
          }
        }
      } catch {
        // Ignore transient poll errors while closing.
      }
    };
    poll();
    const timer = window.setInterval(poll, 700);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, []);

  useEffect(() => {
    logEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [state?.events.length]);

  const handleToggleMount = async () => {
    if (!state || busy) return;
    setBusy(true);
    try {
      const snap = state.mounted
        ? await invoke<StateSnapshot>("unmount_drive")
        : await invoke<StateSnapshot>("mount_drive", { drive, flatMode });
      setState(snap);
    } finally {
      setBusy(false);
    }
  };

  const handleSyncNow = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const snap = await invoke<StateSnapshot>("sync_now");
      setState(snap);
    } finally {
      setBusy(false);
    }
  };

  const handleOpenExplorer = async (repo?: string) => {
    await invoke("open_explorer", { subPath: repo ?? null });
  };

  const handleOpenGitHub = async (e: React.MouseEvent, repo: string) => {
    e.stopPropagation();
    await invoke("open_github_repo", { repo });
  };

  const handleCreateRepo = async (e: React.FormEvent) => {
    e.preventDefault();
    const name = newRepo.trim();
    if (!name || busy) return;
    setBusy(true);
    try {
      const snap = await invoke<StateSnapshot>("create_private_repo", { name });
      setState(snap);
      setNewRepo("");
    } finally {
      setBusy(false);
    }
  };

  const handleReconnect = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const snap = await invoke<StateSnapshot>("reconnect_github");
      setState(snap);
    } finally {
      setBusy(false);
    }
  };

  const handleClear = async () => {
    const snap = await invoke<StateSnapshot>("clear_events");
    setState(snap);
  };

  const driveOptions = state?.available_drives.length
    ? state.mounted && !state.available_drives.includes(state.drive)
      ? [state.drive, ...state.available_drives]
      : state.available_drives
    : ["U:", "V:", "W:", "X:", "Y:", "Z:"];

  const filteredRepos = (state?.repos ?? []).filter((r) =>
    r.name.toLowerCase().includes(repoFilter.trim().toLowerCase())
  );

  return (
    <div className="sg-app">
      <header className="sg-header">
        <div className="sg-brand-group">
          <div className="sg-brand-pill">
            <DuckMark />
            <span>GITDUCK</span>
          </div>
          <div className={`sg-status-pill ${state?.mounted ? "is-live" : ""}`}>
            <span className="sg-dot" />
            <span>
              {state?.mounted ? `Mounted · ${state.drive}\\` : "Unmounted"}
            </span>
          </div>
          {state && state.pending_count > 0 && (
            <button
              className="sg-pending-pill"
              onClick={handleSyncNow}
              title="Click to flush staged changes immediately"
            >
              <span className="sg-dot-amber" />
              <span>{state.pending_count} queued · Sync now</span>
            </button>
          )}
        </div>

        <div className="sg-header-actions">
          <button
            className="sg-btn sg-btn-ghost"
            onClick={handleReconnect}
            disabled={busy}
            title="Refresh GitHub account and repositories"
          >
            Refresh
          </button>
          <button
            className="sg-btn sg-btn-ghost"
            onClick={() =>
              setEdition((prev) => (prev === "night-ops" ? "focus" : "night-ops"))
            }
          >
            {edition === "night-ops" ? "Night Ops" : "Focus Light"}
          </button>
        </div>
      </header>

      {state && !state.winfsp_installed && (
        <div className="sg-alert">
          WinFsp runtime not found. Install it once in PowerShell:{" "}
          <code>winget install WinFsp.WinFsp</code>
        </div>
      )}

      <section className="sg-grid-top">
        <div className="sg-card">
          <div className="sg-card-label">Virtual Drive</div>
          <div className="sg-row-between">
            <span style={{ fontSize: 13.5, fontWeight: 600 }}>Drive letter</span>
            <select
              className="sg-select"
              value={state?.mounted ? state.drive : drive}
              disabled={state?.mounted || busy}
              onChange={(e) => setDrive(e.target.value)}
            >
              {driveOptions.map((d) => (
                <option key={d} value={d}>
                  {d}\
                </option>
              ))}
            </select>
          </div>

          <div className="sg-switch-row">
            <div>
              <div className="sg-switch-title">Flat default-branch</div>
              <div className="sg-switch-sub">
                Skip extra main\ folder inside each repository
              </div>
            </div>
            <button
              type="button"
              className="sg-switch"
              data-checked={state?.mounted ? state.flat_mode : flatMode}
              disabled={state?.mounted || busy}
              onClick={() => setFlatMode((v) => !v)}
              aria-label="Toggle flat default-branch mode"
            >
              <span className="sg-switch-thumb" />
            </button>
          </div>

          <div className="sg-mount-actions">
            <button
              className={`sg-btn ${state?.mounted ? "sg-btn-danger" : "sg-btn-primary"}`}
              onClick={handleToggleMount}
              disabled={busy || (state !== null && !state.winfsp_installed && !state.mounted)}
            >
              <DriveIcon />
              <span>{state?.mounted ? "Unmount Drive" : "Mount Drive"}</span>
            </button>
            {state?.mounted && (
              <button className="sg-btn" onClick={() => handleOpenExplorer()}>
                <FolderIcon />
                <span>Open Explorer</span>
              </button>
            )}
          </div>
        </div>

        <div className="sg-card">
          <div className="sg-card-label">GitHub Account</div>
          <div className="sg-account-name">
            {state === null
              ? "Connecting..."
              : state.account_login
              ? `@${state.account_login}`
              : "Not connected"}
          </div>
          <div className="sg-account-meta">
            {state?.account_login
              ? `${state.repo_count} owner repositories ready to mount`
              : "Run `gh auth login` or set GITHUB_TOKEN"}
          </div>

          <form className="sg-repo-form" onSubmit={handleCreateRepo}>
            <input
              className="sg-input"
              placeholder="new-private-repo"
              value={newRepo}
              onChange={(e) => setNewRepo(e.target.value)}
            />
            <button
              className="sg-btn"
              type="submit"
              disabled={busy || !state?.account_login || !newRepo.trim()}
            >
              <LockIcon />
              <span>Create</span>
            </button>
          </form>
        </div>
      </section>

      <section className="sg-grid-bottom">
        <div className="sg-card">
          <div className="sg-row-between" style={{ marginBottom: 10 }}>
            <div className="sg-card-label" style={{ marginBottom: 0 }}>
              Repositories ({filteredRepos.length})
            </div>
            <input
              className="sg-input"
              style={{ maxWidth: 160, padding: "5px 10px", fontSize: 12 }}
              placeholder="Filter..."
              value={repoFilter}
              onChange={(e) => setRepoFilter(e.target.value)}
            />
          </div>
          <div className="sg-scroll">
            {filteredRepos.length === 0 ? (
              <div className="sg-empty">
                {state?.account_login ? "No repositories match." : "Sign in to load repositories."}
              </div>
            ) : (
              filteredRepos.map((repo) => (
                <div
                  key={repo.name}
                  className={`sg-repo-item ${!state?.mounted ? "is-disabled" : ""}`}
                  onClick={() => state?.mounted && handleOpenExplorer(repo.name)}
                  role="button"
                  tabIndex={0}
                  title={
                    state?.mounted
                      ? `Open ${state.drive}\\${state.account_login}\\${repo.name} in Explorer`
                      : "Mount drive first to open in Explorer"
                  }
                >
                  <span className="sg-repo-name">
                    {repo.private ? <LockIcon /> : <FolderIcon />}
                    <span>{repo.name}</span>
                  </span>
                  <span className="sg-repo-actions">
                    <span className="sg-repo-badge">{repo.default_branch}</span>
                    <button
                      className="sg-icon-btn"
                      onClick={(e) => handleOpenGitHub(e, repo.name)}
                      title={`Open ${repo.name} on GitHub`}
                    >
                      <ExternalIcon />
                    </button>
                  </span>
                </div>
              ))
            )}
          </div>
        </div>

        <div className="sg-card">
          <div className="sg-row-between" style={{ marginBottom: 10 }}>
            <div className="sg-card-label" style={{ marginBottom: 0 }}>
              Live Sync Activity
            </div>
            <button className="sg-btn sg-btn-ghost" onClick={handleClear}>
              Clear
            </button>
          </div>
          <div className="sg-scroll">
            {(state?.events ?? []).length === 0 ? (
              <div className="sg-empty">
                No activity yet. Mount the drive and drop files straight into Explorer.
              </div>
            ) : (
              (state?.events ?? []).map((ev, idx) => (
                <div key={`${ev.timestamp}-${idx}`} className="sg-event">
                  <span className="sg-event-time">{ev.timestamp}</span>
                  <span className={`sg-event-${ev.kind}`}>{ev.message}</span>
                </div>
              ))
            )}
            <div ref={logEndRef} />
          </div>
        </div>
      </section>
    </div>
  );
}
