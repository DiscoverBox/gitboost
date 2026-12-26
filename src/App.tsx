import { useCallback, useEffect, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { disable as disableAutostart, enable as enableAutostart, isEnabled as autostartEnabled } from "@tauri-apps/plugin-autostart";
import packageMetadata from "../package.json";
import mirrorHubNotice from "../NOTICE?raw";
import { api, getSnapshot } from "./api";
import type { AppSnapshot, DiagnosticReport, DownloadTarget, ImportResult, NodeEntry, NodeTestProgress, PageKey, RouteScope, UsageLogSnapshot } from "./types";
import { currentNode, formatLatency, formatRelativeTime, friendlyError, needsDiscoveryConsent, statusLabel, statusTone, successRate } from "./utils";

const navItems: { key: PageKey; label: string }[] = [
  { key: "overview", label: "总览" },
  { key: "routes", label: "路由清单" },
  { key: "downloads", label: "文件下载" },
  { key: "usage", label: "使用日志" },
  { key: "diagnostics", label: "环境诊断" },
  { key: "settings", label: "设置" },
];
const routesPerPage = 10;
const usesNativeTitleBar = navigator.userAgent.includes("Windows");

function BrandLogo() {
  return (
    <div className="brand-lockup" aria-label="GitBoost">
      <svg className="brand-mark" viewBox="0 0 40 40" aria-hidden="true">
        <rect width="40" height="40" rx="12" />
        <path d="M9 11h7c5 0 8 3 8 8v1c0 4 3 7 7 7h2" />
        <path d="M9 20h7c5 0 8 3 8 8" />
        <circle cx="9" cy="11" r="2" />
        <circle cx="9" cy="20" r="2" />
        <path d="m29 23 4 4-4 4" />
      </svg>
      <span className="wordmark">GitBoost</span>
    </div>
  );
}

function ExternalLinkIcon() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true">
      <path d="M6 4h-2.5A1.5 1.5 0 0 0 2 5.5v7A1.5 1.5 0 0 0 3.5 14h7a1.5 1.5 0 0 0 1.5-1.5V10M9 2h5v5M14 2 7.5 8.5" />
    </svg>
  );
}

function ProjectAuthor({ onOpen }: { onOpen: () => void }) {
  return (
    <section className="project-author" aria-label="GitBoost 项目作者">
      <button type="button" className="author-link" onClick={onOpen} title="打开项目作者主页">
        <img src="/discoverbox.webp" alt="DiscoverBox" />
        <span><strong>DiscoverBox</strong><small>github.com/DiscoverBox</small></span>
        <ExternalLinkIcon />
      </button>
    </section>
  );
}

function Button({ children, tone = "secondary", busy, busyLabel = "处理中…", ...props }: React.ButtonHTMLAttributes<HTMLButtonElement> & { tone?: "primary" | "secondary" | "danger" | "quiet"; busy?: boolean; busyLabel?: React.ReactNode }) {
  return (
    <button {...props} className={`button button--${tone}`} disabled={busy || props.disabled}>
      {busy ? busyLabel : children}
    </button>
  );
}

function NodeTestProgressLine({ progress }: { progress: NodeTestProgress | null }) {
  if (!progress || progress.total === 0) return null;
  const percent = Math.round((progress.completed / progress.total) * 100);
  return (
    <div className="node-test-progress" role="progressbar" aria-label={`可用线路 ${progress.completed}/${progress.total}`} aria-valuemin={0} aria-valuemax={progress.total} aria-valuenow={progress.completed}>
      <span style={{ width: `${percent}%` }} />
    </div>
  );
}

function StatusDot({ status }: { status: NodeEntry["health"]["status"] }) {
  return <span className={`status-dot status-dot--${statusTone(status)}`} aria-hidden="true" />;
}

function Switch({ checked, onChange, label, disabled }: { checked: boolean; onChange: (checked: boolean) => void; label: string; disabled?: boolean }) {
  return (
    <button type="button" className={`switch ${checked ? "switch--on" : ""}`} role="switch" aria-checked={checked} aria-label={label} disabled={disabled} onClick={() => onChange(!checked)}>
      <span />
    </button>
  );
}

function Segmented<T extends string>({ value, options, onChange, disabled = false }: { value: T; options: readonly { value: T; label: string }[]; onChange: (value: T) => void; disabled?: boolean }) {
  return (
    <div className="segmented" aria-busy={disabled || undefined}>
      {options.map((option) => (
        <button key={option.value} disabled={disabled} className={value === option.value ? "is-active" : ""} onClick={() => onChange(option.value)}>
          {option.label}
        </button>
      ))}
    </div>
  );
}

function PageHeader({ eyebrow, title, description, actions }: { eyebrow: string; title: string; description: string; actions?: React.ReactNode }) {
  return (
    <header className="page-header">
      <div>
        <p className="eyebrow">{eyebrow}</p>
        <h1>{title}</h1>
        <p className="page-description">{description}</p>
      </div>
      {actions && <div className="page-actions">{actions}</div>}
    </header>
  );
}

function Modal({ title, children, onClose }: { title: string; children: React.ReactNode; onClose: () => void }) {
  useEffect(() => {
    const close = (event: KeyboardEvent) => event.key === "Escape" && onClose();
    window.addEventListener("keydown", close);
    return () => window.removeEventListener("keydown", close);
  }, [onClose]);
  return (
    <div className="modal-backdrop" onMouseDown={onClose}>
      <section className="modal" role="dialog" aria-modal="true" aria-label={title} onMouseDown={(event) => event.stopPropagation()}>
        <header><h2>{title}</h2><button className="close-button" onClick={onClose} aria-label="关闭">×</button></header>
        {children}
      </section>
    </div>
  );
}

export default function App() {
  const [snapshot, setSnapshot] = useState<AppSnapshot | null>(null);
  const [page, setPage] = useState<PageKey>("overview");
  const [busy, setBusy] = useState<string | null>(null);
  const busyRef = useRef<string | null>(null);
  const [nodeTestProgress, setNodeTestProgress] = useState<NodeTestProgress | null>(null);
  const [toast, setToast] = useState<{ kind: "success" | "error"; text: string; detail: string | null } | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  const nodeTestRunning = nodeTestProgress !== null;

  const reload = useCallback(async () => setSnapshot(await getSnapshot()), []);
  const openProjectLink = useCallback((target: Parameters<typeof api.openProjectLink>[0]) => {
    api.openProjectLink(target).catch((error) => setToast({ kind: "error", ...friendlyError(error) }));
  }, []);
  useEffect(() => { reload().catch((error) => setToast({ kind: "error", ...friendlyError(error) })); }, [reload]);
  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    const snapshotListener = listen<AppSnapshot>("snapshot-updated", (event) => setSnapshot(event.payload));
    const errorListener = listen<string>("operation-error", (event) => setToast({ kind: "error", ...friendlyError(event.payload) }));
    const progressListener = listen<NodeTestProgress>("node-test-progress", (event) => {
      setNodeTestProgress(event.payload.finished ? null : event.payload);
    });
    return () => { snapshotListener.then((unlisten) => unlisten()); errorListener.then((unlisten) => unlisten()); progressListener.then((unlisten) => unlisten()); };
  }, []);
  useEffect(() => {
    if (!toast || toast.kind === "error") return;
    const timer = window.setTimeout(() => setToast(null), 4200);
    return () => window.clearTimeout(timer);
  }, [toast]);

  const run = useCallback(async <T,>(key: string, operation: () => Promise<T>, message?: string | ((result: T) => string | undefined)) => {
    if (busyRef.current) {
      const error = new Error("当前操作尚未完成，请稍候");
      setToast({ kind: "error", ...friendlyError(error) });
      throw error;
    }
    busyRef.current = key;
    setBusy(key);
    try {
      const result = await operation();
      if (result && typeof result === "object" && "settings" in result && "nodes" in result && "routes" in result && "environment" in result) {
        setSnapshot(result as unknown as AppSnapshot);
      }
      else await reload();
      const successMessage = typeof message === "function" ? message(result) : message;
      if (successMessage) setToast({ kind: "success", text: successMessage, detail: null });
      return result;
    } catch (error) {
      setToast({ kind: "error", ...friendlyError(error) });
      throw error;
    } finally {
      if (busyRef.current === key) {
        busyRef.current = null;
        setBusy(null);
      }
      if (key === "test-all") setNodeTestProgress(null);
    }
  }, [reload]);

  if (!snapshot) return <div className="splash"><BrandLogo /><p>正在读取 Git 环境…</p></div>;

  return (
    <div className={`app-shell ${usesNativeTitleBar ? "app-shell--native-titlebar" : ""}`}>
      {!usesNativeTitleBar && <div className="window-drag" data-tauri-drag-region />}
      <aside className="sidebar">
        <div className="brand-block">
          <button type="button" className="brand-project-link" onClick={() => openProjectLink("repository")} aria-label="查看 GitBoost 项目" title="https://github.com/DiscoverBox/gitboost">
            <BrandLogo />
          </button>
        </div>
        <nav aria-label="主要导航">
          {navItems.map((item) => <button key={item.key} className={page === item.key ? "is-active" : ""} onClick={() => setPage(item.key)}>{item.label}</button>)}
        </nav>
        <ProjectAuthor onOpen={() => openProjectLink("author")} />
        <div className="sidebar-status">
          <div className="line-glyph" data-on={snapshot.environment.routingActive}><span /><span /><span /></div>
          <div><strong>{snapshot.environment.routingActive ? "加速已开启" : snapshot.settings.accelerationEnabled ? "路由未完全生效" : "当前为直连"}</strong><small>{snapshot.settings.accelerationEnabled ? "自动线路" : "GitHub"}</small></div>
        </div>
      </aside>
      <main className="main-content">
        {page === "overview" && <Overview snapshot={snapshot} busy={busy} nodeTestProgress={nodeTestProgress} nodeTestRunning={nodeTestRunning} run={run} go={setPage} />}
        {page === "routes" && <Routes snapshot={snapshot} busy={busy} run={run} />}
        {page === "downloads" && <Downloads busy={busy} run={run} />}
        {page === "usage" && <UsageLogs snapshot={snapshot} busy={busy} run={run} />}
        {page === "diagnostics" && <Diagnostics snapshot={snapshot} busy={busy} />}
        {page === "settings" && <Settings snapshot={snapshot} busy={busy} nodeTestProgress={nodeTestProgress} nodeTestRunning={nodeTestRunning} run={run} onImport={() => setImportOpen(true)} onOpenMirrorHub={() => openProjectLink("mirrorhub")} />}
      </main>
      {toast && (
        <div className={`toast toast--${toast.kind}`} role={toast.kind === "error" ? "alert" : "status"}>
          <div className="toast-body">
            {toast.text}
            {toast.detail && <details className="toast-detail"><summary>技术详情</summary><p>{toast.detail}</p></details>}
          </div>
          {toast.kind === "error" && <button type="button" className="toast-close" onClick={() => setToast(null)} aria-label="关闭提示">×</button>}
        </div>
      )}
      {importOpen && <ImportNodes busy={busy} run={run} onClose={() => setImportOpen(false)} />}
    </div>
  );
}

type Runner = <T>(key: string, operation: () => Promise<T>, message?: string | ((result: T) => string | undefined)) => Promise<T>;

function DiscoveryNotice() {
  return (
    <ul className="modal-intro">
      <li>第三方节点可能获知你访问的仓库名称，包括私有仓库名称。</li>
      <li>匿名检测不会使用你的 GitHub 登录凭据。</li>
      <li>自动发现需要 GitBoost 在后台运行。</li>
      <li>应用异常退出后，可能需要重新启动 GitBoost 恢复 Git 访问。</li>
    </ul>
  );
}

function Overview({ snapshot, busy, nodeTestProgress, nodeTestRunning, run, go }: { snapshot: AppSnapshot; busy: string | null; nodeTestProgress: NodeTestProgress | null; nodeTestRunning: boolean; run: Runner; go: (page: PageKey) => void }) {
  const global = snapshot.settings.routeScope === "global";
  const discovery = !global && snapshot.settings.autoDiscoverPublicRepos;
  const node = currentNode(snapshot.nodes, snapshot.settings.currentNodeId);
  const active = snapshot.environment.routingActive;
  const usable = snapshot.nodes.filter((item) => item.enabled && item.health.inAutoPool && ["available", "slow"].includes(item.health.status));
  const lineOptions = [
    { value: "automatic", label: "自动选择" },
    { value: "direct", label: "直连" },
  ] as const;
  const [consent, setConsent] = useState<(() => void) | null>(null);
  const [trace2Choice, setTrace2Choice] = useState<{ target: string; key: string; message: string } | null>(null);
  const apply = (key: string, enabled: boolean, message: string, replaceTrace2Target = false) => run(key, () => api.setAcceleration(enabled, replaceTrace2Target), message).catch(() => undefined);
  const requestEnable = (key: string, message: string) => run(key, api.getTrace2TargetConflict).then((target) => {
    if (target) setTrace2Choice({ target, key, message });
    else apply(key, true, message);
  }).catch(() => undefined);
  const confirmed = snapshot.settings.consentAcknowledgedAt && !needsDiscoveryConsent(snapshot.settings, snapshot.settings.routeScope);
  const enableWithConsent = (proceed: () => void) => (confirmed ? proceed() : setConsent(() => proceed));
  const toggle = () => {
    if (snapshot.settings.accelerationEnabled) apply("toggle", false, "已恢复 GitHub 直连");
    else enableWithConsent(() => requestEnable("toggle", "加速配置已写入并验证"));
  };
  const changeMode = (mode: "automatic" | "direct") => {
    if (mode === "direct") apply("line-mode", false, "已关闭加速，当前使用 GitHub 直连");
    else enableWithConsent(() => requestEnable("line-mode", "已切换为自动选择，加速已开启"));
  };
  return (
    <div className="page">
      <PageHeader eyebrow="运行状态" title={active ? "读取线路已接入" : snapshot.settings.accelerationEnabled ? "路由未完全生效" : "使用 GitHub 原地址，按需加速"} description="GitBoost 改写 GitHub HTTPS 读取地址，仓库中保存的 origin 保持不变。" actions={<Button tone={snapshot.settings.accelerationEnabled ? "secondary" : "primary"} busy={busy === "toggle"} disabled={busy === "line-mode"} onClick={toggle}>{snapshot.settings.accelerationEnabled ? "关闭加速" : "开启加速"}</Button>} />

      <section className="status-board">
        <div className="status-primary">
          <div className={`status-ring ${active ? "is-on" : ""}`}><span /></div>
          <div><span className="label">Git 配置</span><strong>{active ? "已生效" : snapshot.settings.accelerationEnabled ? "未完全生效" : "未接入"}</strong><p>{snapshot.environment.includeRegistered ? "独立配置已注册" : "首次开启时注册独立配置"}</p></div>
        </div>
        <dl className="status-facts">
          <div><dt>路由范围</dt><dd>{global ? "全局加速" : discovery ? "仅加速清单 · 自动发现" : "仅加速清单"}</dd></div>
          <div><dt>线路模式</dt><dd>{snapshot.settings.accelerationEnabled ? "自动选择" : "GitHub 直连"}</dd></div>
          <div><dt>连接质量</dt><dd>{node ? `${statusLabel[node.health.status]} · ${formatLatency(node.health.medianLatencyMs)}` : "尚未选路"}</dd></div>
          <div><dt>最近检测</dt><dd>{node ? formatRelativeTime(node.health.checkedAt) : "尚未检测"}</dd></div>
        </dl>
      </section>

      {!snapshot.environment.gitAvailable && <div className="notice notice--danger"><strong>未检测到系统 Git</strong><p>请先安装 Git（Windows 推荐 Git for Windows），然后再开启加速。</p></div>}
      {!snapshot.settings.accelerationEnabled && snapshot.settings.consentAcknowledgedAt && !confirmed && (
        <div className="notice notice--warning"><strong>自动发现需要单独确认</strong><p>当前加速已关闭。升级后，点击“开启加速”并确认隐私提示即可恢复。只想使用原有清单时，可先在“路由清单”关闭自动发现。</p></div>
      )}
      {discovery && snapshot.environment.discoveryWarning && <div className="notice notice--warning"><strong>自动发现公开仓库</strong><p>{snapshot.environment.discoveryWarning}</p></div>}
      {snapshot.environment.trace2TargetOverridden && <div className="notice notice--danger"><strong>GitBoost 的 Trace2 接入已失效</strong><p>其他工具覆盖了当前 target，自动故障切换和使用日志无法工作。</p><Button tone="quiet" busy={busy === "trace2-restore"} onClick={() => apply("trace2-restore", false, "已关闭加速并恢复现有 Trace2")}>恢复现有 Trace2</Button></div>}
      {snapshot.environment.conflictScanError ? <div className="notice notice--danger"><strong>URL 重写冲突检查失败</strong><p>{snapshot.environment.conflictScanError}</p><Button tone="quiet" onClick={() => go("diagnostics")}>查看诊断</Button></div> : snapshot.environment.conflicts > 0 && <div className="notice notice--warning"><strong>发现 {snapshot.environment.conflicts} 条 URL 重写冲突</strong><p>GitBoost 不会覆盖它们。请先到环境诊断查看来源。</p><Button tone="quiet" onClick={() => go("diagnostics")}>查看诊断</Button></div>}
      {!usable.length && <div className="notice"><strong>自动线路池中还没有可用线路</strong><p>系统线路和自定义节点都必须先通过真实 Git 检测。</p><Button tone="quiet" busy={busy === "test-all" || nodeTestRunning} busyLabel={nodeTestProgress ? `可用 ${nodeTestProgress.completed}/${nodeTestProgress.total}` : undefined} onClick={() => run("test-all", api.testAllNodes, "线路检测完成").catch(() => undefined)}>立即检测</Button></div>}

      <section className="section-block">
        <div className="section-title"><div><h2>线路控制</h2><p>切换只影响下一次 Git 操作；已开始的 clone 需要手动重试。</p></div><Button busy={busy === "test-all" || nodeTestRunning} busyLabel={nodeTestProgress ? `可用 ${nodeTestProgress.completed}/${nodeTestProgress.total}` : undefined} onClick={() => run("test-all", api.testAllNodes, "节点检测完成").catch(() => undefined)}>重新测速</Button></div>
        <NodeTestProgressLine progress={nodeTestProgress} />
        <div className="control-row">
          <label>线路模式</label>
          <Segmented value={snapshot.settings.accelerationEnabled ? "automatic" : "direct"} options={lineOptions} disabled={busy === "line-mode" || busy === "toggle"} onChange={changeMode} />
        </div>
      </section>

      <footer className="page-footnote">{discovery ? "自动发现需要 GitBoost 在后台运行。正常退出后只保留手动清单规则。第三方节点可能获知私有仓库名称。" : "应用退出后，最后一次成功写入的 Git 配置仍会生效。第三方节点可看到所加速仓库的路径和传输内容。"}</footer>
      {consent && (
        <Modal title="首次开启加速" onClose={() => setConsent(null)}>
          <div className="modal-body">
            <p className="modal-intro">开启后，{global ? "所有 GitHub HTTPS 仓库" : discovery ? "清单内仓库和自动发现的可匿名读取仓库" : "清单内公开仓库"}的读取流量将经过第三方加速节点，节点可以看到被访问的仓库路径和传输内容。</p>
            {discovery && <>
              <p className="modal-intro">自动发现已开启，GitBoost 会通过当前节点匿名检测清单外的仓库。你可以在「路由清单」中关闭此功能。</p>
              <DiscoveryNotice />
            </>}
            <p className="modal-intro">仓库中保存的 origin 保持不变，push 仍直连 GitHub。</p>
          </div>
          <footer className="modal-footer"><span /><Button onClick={() => setConsent(null)}>取消</Button><Button tone="primary" onClick={() => { const proceed = consent; setConsent(null); if (proceed) run("consent", api.acknowledgeConsent).then(proceed).catch(() => undefined); }}>了解并开启加速</Button></footer>
        </Modal>
      )}
      {trace2Choice && (
        <Modal title="Git Trace2 已被其他工具使用" onClose={() => setTrace2Choice(null)}>
          <div className="modal-body">
            <p className="modal-intro">Git 同一时间只能向一个 Trace2 target 写入事件。请选择由 GitBoost 接管，或保留当前工具并继续使用 GitHub 直连。</p>
            <p className="modal-intro"><code>{trace2Choice.target}</code></p>
          </div>
          <footer className="modal-footer">
            <span />
            <Button onClick={() => { setTrace2Choice(null); run("trace2-choice", api.restoreGitConfig, "已保留现有 Trace2 配置").catch(() => undefined); }}>保留现有 Trace2</Button>
            <Button tone="primary" onClick={() => { const choice = trace2Choice; setTrace2Choice(null); apply(choice.key, true, choice.message, true); }}>切换到 GitBoost</Button>
          </footer>
        </Modal>
      )}
    </div>
  );
}

function CustomNodeSettings({ snapshot, busy, nodeTestProgress, nodeTestRunning, run, onImport }: { snapshot: AppSnapshot; busy: string | null; nodeTestProgress: NodeTestProgress | null; nodeTestRunning: boolean; run: Runner; onImport: () => void }) {
  const [editing, setEditing] = useState<NodeEntry | null>(null);
  const customNodes = snapshot.nodes.filter((node) => !node.builtIn);
  const systemCount = snapshot.nodes.length - customNodes.length;
  return (
    <section className="section-block node-settings" aria-labelledby="custom-nodes-title">
      <div className="section-title">
        <div><h2 id="custom-nodes-title">自定义节点</h2><p>添加并管理自己的代理地址；系统节点仍由 GitBoost 自动维护。</p></div>
        <div className="section-actions"><Button onClick={onImport}>添加节点</Button><Button busy={busy === "test-all" || nodeTestRunning} busyLabel={nodeTestProgress ? `可用 ${nodeTestProgress.completed}/${nodeTestProgress.total}` : undefined} onClick={() => run("test-all", api.testAllNodes, "线路检测完成").catch(() => undefined)}>检测线路</Button></div>
      </div>
      <NodeTestProgressLine progress={nodeTestProgress} />
      <div className="node-settings-list">
        {customNodes.map((node) => (
          <div className={`node-setting-row ${!node.enabled ? "is-disabled" : ""}`} key={node.id}>
            <div className="node-name"><StatusDot status={node.health.status} /><div><strong>{node.name}</strong><code>{node.rewriteBase}</code></div></div>
            <div className="node-health">
              <strong className={`status-text status-text--${statusTone(node.health.status)}`}>{statusLabel[node.health.status]}</strong>
              <span>{successRate(node.health)} 成功 · {formatLatency(node.health.medianLatencyMs)}</span>
              <span>{formatRelativeTime(node.health.checkedAt)}</span>
            </div>
            <div className="row-actions"><Button tone="quiet" busy={busy === `test-${node.id}`} onClick={() => run(`test-${node.id}`, () => api.testNode(node.id), `${node.name} 检测完成`).catch(() => undefined)}>检测</Button><button className="more-button" onClick={() => setEditing(node)} aria-label={`管理 ${node.name}`}>•••</button></div>
            {node.health.failureReason && <p className="row-detail">{node.health.failureReason}</p>}
          </div>
        ))}
        {!customNodes.length && <div className="empty-state compact"><strong>还没有自定义节点</strong><p>通常无需添加，GitBoost 会自动使用系统线路。</p></div>}
      </div>
      <div className="node-settings-note">
        <span>系统线路 {systemCount} 个 · 使用公开仓库进行隔离检测，不修改全局 Git 配置</span>
        <Button
          tone="quiet"
          busy={busy === "refresh-system-nodes"}
          onClick={() => run(
            "refresh-system-nodes",
            api.refreshSystemNodes,
            (changed) => changed ? "系统线路已更新" : "系统线路已是最新",
          ).catch(() => undefined)}
        >
          刷新系统线路
        </Button>
      </div>
      {editing && <ManageNode node={editing} busy={busy} run={run} onClose={() => setEditing(null)} />}
    </section>
  );
}

function ManageNode({ node, busy, run, onClose }: { node: NodeEntry; busy: string | null; run: Runner; onClose: () => void }) {
  const [name, setName] = useState(node.name);
  return (
    <Modal title="管理节点" onClose={onClose}>
      <div className="modal-body"><label className="field"><span>名称</span><input value={name} onChange={(event) => setName(event.target.value)} /></label><div className="readonly-field"><span>重写前缀</span><code>{node.rewriteBase}</code></div><div className="setting-row"><div><strong>允许加入自动线路池</strong><p>停用后保留检测记录，但不会进入自动线路池。</p></div><Switch label="允许加入自动线路池" checked={node.enabled} onChange={(enabled) => run("node-enable", () => api.setNodeEnabled(node.id, enabled), enabled ? "节点已启用" : "节点已停用").catch(() => undefined)} /></div></div>
      <footer className="modal-footer"><Button tone="danger" onClick={() => run("node-delete", () => api.deleteNode(node.id), "节点已删除").then(onClose).catch(() => undefined)}>删除</Button><span /><Button onClick={onClose}>取消</Button><Button tone="primary" busy={busy === "node-save"} disabled={!name.trim()} onClick={() => run("node-save", () => api.renameNode(node.id, name.trim()), "名称已保存").then(onClose).catch(() => undefined)}>保存</Button></footer>
    </Modal>
  );
}

function ImportNodes({ busy, run, onClose }: { busy: string | null; run: Runner; onClose: () => void }) {
  const [text, setText] = useState("");
  const [result, setResult] = useState<ImportResult | null>(null);
  const finishImport = (next: ImportResult) => {
    if (next.imported > 0 && next.rejected.length === 0) onClose();
    else setResult(next);
  };
  const importMessage = (next: ImportResult) => {
    if (next.imported === 0) return undefined;
    const details = [`已添加 ${next.imported} 个节点`];
    if (next.duplicates > 0) details.push(`跳过 ${next.duplicates} 个重复地址`);
    if (next.rejected.length > 0) details.push(`${next.rejected.length} 个地址未添加`);
    return details.join("，");
  };
  const importFile = async () => {
    const selected = await open({ multiple: false, filters: [{ name: "GitBoost 节点", extensions: ["json"] }] });
    if (typeof selected === "string") {
      setResult(null);
      finishImport(await run("import-file", () => api.importNodeFile(selected), importMessage));
    }
  };
  const importText = async () => {
    setResult(null);
    finishImport(await run("import-text", () => api.importNodes(text), importMessage));
  };
  return (
    <Modal title="添加节点" onClose={onClose}>
      <div className="modal-body"><p className="modal-intro">每行输入一个代理地址，应用会自动补全 GitHub 重写路径。</p><textarea className="import-area" value={text} onChange={(event) => { setText(event.target.value); setResult(null); }} placeholder="https://proxy.example" aria-label="代理地址" spellCheck={false} /><p className="field-help">仅接受 HTTPS。含用户名、密码、Token、查询参数、片段或占位符的地址会被拒绝。</p>{result && <div className={`import-result ${result.rejected.length > 0 || result.imported === 0 ? "import-result--warning" : ""}`} aria-live="polite"><strong>{result.imported > 0 ? `已添加 ${result.imported} 个节点` : "没有添加新节点"}</strong><p>{[result.duplicates > 0 ? `${result.duplicates} 个重复地址已跳过` : "", result.rejected.length > 0 ? `${result.rejected.length} 个地址未添加` : ""].filter(Boolean).join("；") || "输入中没有可添加的节点。"}</p>{result.rejected.length > 0 && <ul>{result.rejected.map((item, index) => <li key={`${item.input}-${index}`}><code>{item.input}</code><span>{item.reason}</span></li>)}</ul>}</div>}</div>
      <footer className="modal-footer"><Button busy={busy === "import-file"} onClick={() => importFile().catch(() => undefined)}>从 JSON 导入</Button><span /><Button onClick={onClose}>取消</Button><Button tone="primary" busy={busy === "import-text"} disabled={!text.trim()} onClick={() => importText().catch(() => undefined)}>添加</Button></footer>
    </Modal>
  );
}

function Routes({ snapshot, busy, run }: { snapshot: AppSnapshot; busy: string | null; run: Runner }) {
  const [url, setUrl] = useState("");
  const [query, setQuery] = useState("");
  const [routePage, setRoutePage] = useState(1);
  const global = snapshot.settings.routeScope === "global";
  const discovery = snapshot.settings.autoDiscoverPublicRepos;
  const [confirmDiscovery, setConfirmDiscovery] = useState(false);
  const changeScope = (scope: RouteScope, confirm = false) => {
    if (!confirm && snapshot.settings.accelerationEnabled && needsDiscoveryConsent(snapshot.settings, scope)) {
      setConfirmDiscovery(true);
      return;
    }
    setConfirmDiscovery(false);
    run("route-scope", () => api.setRouteScope(scope, confirm), "路由范围已更新").catch(() => undefined);
  };
  const setDiscovery = (enabled: boolean) => {
    setConfirmDiscovery(false);
    run("discovery", () => api.setAutoDiscoverPublicRepos(enabled), (next) => {
      if (enabled) return next.settings.accelerationEnabled ? "自动发现已开启" : "已启用自动发现，开启加速后生效";
      return snapshot.settings.accelerationEnabled && !next.settings.accelerationEnabled
        ? "手动清单为空，已关闭自动发现和加速" : "自动发现已关闭";
    }).catch(() => undefined);
  };
  const normalizedQuery = query.trim().toLowerCase();
  const visibleRoutes = snapshot.routes.filter((route) => route.repositoryUrl.toLowerCase().includes(normalizedQuery));
  const routePageCount = Math.max(1, Math.ceil(visibleRoutes.length / routesPerPage));
  const currentRoutePage = Math.min(routePage, routePageCount);
  const pagedRoutes = visibleRoutes.slice((currentRoutePage - 1) * routesPerPage, currentRoutePage * routesPerPage);
  useEffect(() => setRoutePage((page) => Math.min(page, routePageCount)), [routePageCount]);
  return (
    <div className="page">
      <PageHeader eyebrow="安全边界" title="路由清单" description={global ? "所有 GitHub HTTPS 仓库读取都会经过当前加速节点。" : discovery ? "清单内仓库优先使用加速线路。自动发现需要 GitBoost 在后台运行。" : "只有清单中的公开仓库会走外部节点。"} />
      <section className="scope-picker"><div><strong>路由范围</strong><p>{!global && discovery ? "第三方节点可能获知私有仓库名称。" : "如需隐藏私有仓库名称，请选择仅加速清单并关闭自动发现。"}</p></div><Segmented<RouteScope> disabled={!!busy} value={snapshot.settings.routeScope} options={[{ value: "allowlist", label: "仅加速清单" }, { value: "global", label: "全局加速" }]} onChange={changeScope} /></section>
      {!global && (
        <section className="scope-picker">
          <div><strong>自动发现公开仓库</strong><p>自动检测清单外的仓库，匿名可读取时使用加速线路，否则回落 GitHub 直连。</p></div>
          <Switch label="自动发现公开仓库" checked={discovery} disabled={!!busy} onChange={(enabled) => enabled ? setConfirmDiscovery(true) : setDiscovery(false)} />
        </section>
      )}
      {!global && discovery && snapshot.environment.discoveryWarning && <div className="notice notice--warning">{snapshot.environment.discoveryWarning}</div>}
      {confirmDiscovery && (
        <Modal title="开启自动发现公开仓库？" onClose={() => setConfirmDiscovery(false)}>
          <div className="modal-body">
            <p className="modal-intro">GitBoost 将通过第三方加速节点匿名检测仓库是否可以读取。</p>
            <DiscoveryNotice />
            {snapshot.environment.discoveryWarning && <p className="modal-intro">{snapshot.environment.discoveryWarning}</p>}
          </div>
          <footer className="modal-footer"><span /><Button onClick={() => setConfirmDiscovery(false)}>取消</Button><Button tone="primary" onClick={() => global ? changeScope("allowlist", true) : setDiscovery(true)}>了解并开启</Button></footer>
        </Modal>
      )}
      {global ? <div className="notice notice--warning"><strong>全局加速不会使用项目清单</strong><p>Git 无法自动区分公开和私有仓库，所有 GitHub HTTPS 读取都会经过当前节点。</p></div> :
        <section className="section-block route-editor">
          <div className="section-title"><div><h2>公开加速仓库</h2><p>输入 owner/repository，或完整的 GitHub HTTPS 地址；可带或不带 .git。</p></div></div>
          <div className="route-input"><input value={url} onChange={(event) => setUrl(event.target.value)} placeholder="owner/repository 或完整 GitHub 地址" aria-label="GitHub 仓库" onKeyDown={(event) => { if (event.key === "Enter" && url.trim()) run("add-route", () => api.addRoute(url), "路由已加入清单").then(() => setUrl("")).catch(() => undefined); }} /><Button tone="primary" busy={busy === "add-route"} disabled={!url.trim()} onClick={() => run("add-route", () => api.addRoute(url), "路由已加入清单").then(() => setUrl("")).catch(() => undefined)}>加入清单</Button></div>
          <div className="route-list-toolbar"><div className="route-list-summary"><strong>已添加仓库</strong><span>{normalizedQuery ? `${visibleRoutes.length} / ${snapshot.routes.length} 个` : `${snapshot.routes.length} 个`}</span></div>{snapshot.routes.length > 0 && <div className="route-search"><input type="search" value={query} onChange={(event) => { setQuery(event.target.value); setRoutePage(1); }} placeholder="搜索仓库地址" aria-label="搜索已添加仓库" /></div>}</div>
          <div className="route-list">
            {pagedRoutes.map((route) => <div key={route.id}><div><code>{route.repositoryUrl}</code></div><Button tone="quiet" onClick={() => run("delete-route", () => api.deleteRoute(route.id), "路由已删除").catch(() => undefined)}>删除</Button></div>)}
            {!snapshot.routes.length && <div className="empty-state compact"><strong>清单为空</strong><p>{discovery ? "自动发现已开启，无需手动添加仓库。" : "添加公开仓库或开启自动发现后即可启用加速。"}</p></div>}
            {snapshot.routes.length > 0 && !visibleRoutes.length && <div className="empty-state compact"><strong>没有匹配的仓库</strong><p>换个关键词试试。</p></div>}
          </div>
          {routePageCount > 1 && <nav className="route-pagination" aria-label="仓库列表分页"><Button disabled={currentRoutePage === 1} onClick={() => setRoutePage((page) => page - 1)}>上一页</Button><span aria-live="polite">第 {currentRoutePage} / {routePageCount} 页</span><Button disabled={currentRoutePage === routePageCount} onClick={() => setRoutePage((page) => page + 1)}>下一页</Button></nav>}
        </section>}
    </div>
  );
}

function Downloads({ busy, run }: { busy: string | null; run: Runner }) {
  const [url, setUrl] = useState("");
  const [target, setTarget] = useState<DownloadTarget | null>(null);
  const [attemptedNodeIds, setAttemptedNodeIds] = useState<string[]>([]);
  const [hasRemaining, setHasRemaining] = useState(false);
  const [lastAttemptFailed, setLastAttemptFailed] = useState(false);
  const download = async () => {
    try {
      await run("download-open", async () => {
        const result = await api.openDownload(url, attemptedNodeIds);
        setTarget(result.target);
        setAttemptedNodeIds((attempted) => [...attempted, ...result.attemptedNodeIds]);
        setHasRemaining(result.hasRemaining);
        if (result.failure) throw result.failure;
        return result.target;
      }, (next) => `已通过 ${next.nodeName} 在浏览器中打开地址`);
      setLastAttemptFailed(false);
    } catch (error) {
      setLastAttemptFailed(true);
      throw error;
    }
  };
  const changeUrl = (value: string) => {
    setUrl(value);
    setTarget(null);
    setAttemptedNodeIds([]);
    setHasRemaining(false);
    setLastAttemptFailed(false);
  };
  return (
    <div className="page">
      <PageHeader eyebrow="GitHub 地址" title="文件下载" description="粘贴公开 GitHub 或 Raw 地址；当前线路不可用时会自动检测其他线路，再交给默认浏览器打开。" />
      <section className="download-card">
        <label htmlFor="download-url">GitHub 地址</label>
        <div className="download-input">
          <input id="download-url" value={url} disabled={busy === "download-open"} onChange={(event) => changeUrl(event.target.value)} placeholder="https://github.com/... 或 https://raw.githubusercontent.com/..." spellCheck={false} onKeyDown={(event) => { if (event.key === "Enter" && url.trim()) download().catch(() => undefined); }} />
          <Button tone="primary" busy={busy === "download-open"} busyLabel="检测线路…" disabled={!url.trim()} onClick={() => download().catch(() => undefined)}>开始下载</Button>
        </div>
        <p>只检查地址格式，不会直连 GitHub 验证文件；实际可用性由当前线路探测。</p>
      </section>
      <section className="section-block">
        <div className="section-title"><div><h2>下载线路</h2><p>下载操作独立于 Git 路由清单。节点失败时不会静默改为 GitHub 直连。</p></div></div>
        {target ? <><dl className="download-target"><div><dt>目标</dt><dd>{target.fileName}</dd></div><div><dt>线路</dt><dd>{target.nodeName}</dd></div></dl>{hasRemaining ? <div className="download-retry"><p>{lastAttemptFailed ? "本次检测的线路均未能获取此文件，可继续检测剩余线路。" : "需要时可改用自动池中的下一条线路。"}</p><Button busy={busy === "download-open"} busyLabel="检测线路…" onClick={() => download().catch(() => undefined)}>换线路重试</Button></div> : lastAttemptFailed ? <div className="download-retry"><p>自动线路池中的线路均无法获取此文件。</p></div> : null}</> : <div className="empty-state compact"><strong>等待 GitHub 地址</strong><p>支持 github.com 和 raw.githubusercontent.com 下的公开地址。</p></div>}
      </section>
      <footer className="page-footnote">第三方节点可以看到公开仓库路径和文件名。GitBoost 不支持带凭据、Token、查询参数或片段的地址。</footer>
    </div>
  );
}

function Diagnostics({ snapshot, busy }: { snapshot: AppSnapshot; busy: string | null }) {
  const [repositoryPath, setRepositoryPath] = useState("");
  const [report, setReport] = useState<DiagnosticReport | null>(null);
  const [diagnosticError, setDiagnosticError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const diagnose = async () => { setRunning(true); setDiagnosticError(null); setReport(null); try { setReport(await api.runDiagnostics(repositoryPath)); } catch (error) { setDiagnosticError(friendlyError(error).text); } finally { setRunning(false); } };
  const copy = () => report && navigator.clipboard.writeText(report.reportText);
  return (
    <div className="page">
      <PageHeader eyebrow="可解释性" title="环境诊断" description="检查 Git 路径、独立配置、URL 重写冲突和显式 pushurl；报告会自动脱敏。" actions={<Button tone="primary" busy={running || busy === "diagnose"} onClick={() => diagnose().catch(() => undefined)}>运行诊断</Button>} />
      <section className="diagnostic-summary">
        <div><span>系统 Git</span><strong>{snapshot.environment.gitAvailable ? snapshot.environment.gitVersion : "未找到"}</strong><code>{snapshot.environment.gitPath ?? "—"}</code></div>
        <div><span>独立配置</span><strong>{snapshot.environment.includeRegistered ? "已注册" : "未注册"}</strong><code>{snapshot.environment.configPath}</code></div>
        <div><span>重写冲突</span><strong className={snapshot.environment.conflicts || snapshot.environment.conflictScanError ? "danger-text" : ""}>{snapshot.environment.conflictScanError ? "检查失败" : snapshot.environment.conflicts ? `${snapshot.environment.conflicts} 条` : "未发现"}</strong><p>{snapshot.environment.conflictScanError ?? "不覆盖其他应用或用户配置。"}</p></div>
      </section>
      <section className="section-block">
        <div className="section-title"><div><h2>仓库检查</h2><p>可选。检查你主动指定的本地仓库是否设置了显式 pushurl。</p></div></div>
        <div className="route-input"><input value={repositoryPath} onChange={(event) => setRepositoryPath(event.target.value)} placeholder="仓库本地路径（可留空）" /><Button onClick={() => setRepositoryPath("")}>清空</Button></div>
      </section>
      {diagnosticError && <div className="notice notice--danger"><strong>诊断运行失败</strong><p>{diagnosticError}</p></div>}
      {report && <section className="report-block"><header><div><h2>诊断结果</h2><p>{new Date(report.generatedAt).toLocaleString("zh-CN")}</p></div><Button onClick={copy}>复制脱敏报告</Button></header><dl><div><dt>保存值</dt><dd><code>{report.originalUrl}</code></dd></div><div><dt>fetch 有效地址</dt><dd><code>{report.fetchUrl ?? "无法解析"}</code></dd></div><div><dt>push 有效地址</dt><dd><code>{report.pushUrl ?? "无法解析"}</code></dd></div><div><dt>显式 pushurl</dt><dd className={report.explicitPushUrl || report.repositoryError ? "danger-text" : ""}><code>{report.repositoryError ? "检查失败" : report.explicitPushUrl ?? "未检测到"}</code></dd></div></dl>{report.warnings.map((warning) => <div className="report-warning" key={warning}>{warning}</div>)}</section>}
    </div>
  );
}

function UsageLogs({ snapshot, busy, run }: { snapshot: AppSnapshot; busy: string | null; run: Runner }) {
  const [usage, setUsage] = useState<UsageLogSnapshot | null>(null);
  const load = useCallback(() => api.getUsageLog().then(setUsage), []);
  useEffect(() => {
    load().catch(() => undefined);
    const timer = window.setInterval(() => load().catch(() => undefined), 5000);
    return () => window.clearInterval(timer);
  }, [load]);
  const copy = () => {
    if (!usage) return;
    const text = usage.events.map((event) => [
      new Date(event.occurredAt).toLocaleString("zh-CN"),
      `git ${event.command}`,
      event.repository,
      event.route === "accelerated" ? `${event.nodeName ?? "加速节点"} (${event.connectionHost})` : event.route === "direct" ? `GitHub 直连 (${event.connectionHost})` : `其他重写 (${event.connectionHost})`,
      event.succeeded ? "成功" : `失败 (${event.exitCode})`,
      `${event.durationMs} ms`,
    ].join("\t")).join("\n");
    navigator.clipboard.writeText(text);
  };
  const configured = usage?.enabled && snapshot.environment.includeRegistered;
  const auditActive = configured && usage.listening && !snapshot.environment.trace2TargetOverridden;
  return (
    <div className="page">
      <PageHeader eyebrow="实际连接" title="使用日志" description="记录 Git 实际启动的 HTTPS 远端连接，用来确认本次 clone、fetch 或 pull 究竟走了加速节点还是 GitHub 直连。" actions={<><Button onClick={copy} disabled={!usage?.events.length}>复制日志</Button><Button busy={busy === "usage-clear"} onClick={() => run("usage-clear", api.clearLogs, "本地日志已清理").then(load).catch(() => undefined)}>清空</Button></>} />
      <section className="audit-summary">
        <div><span className={`audit-light ${auditActive ? "is-on" : ""}`} /><div><small>审计状态</small><strong>{auditActive ? "正在记录" : usage?.enabled ? "等待接入" : "已关闭"}</strong></div></div>
        <div><small>配置状态</small><strong>{configured ? "已写入 Git 全局包含项" : "开启加速后接入"}</strong></div>
        <div><small>本机记录</small><strong>{usage ? `${usage.events.length} 条` : "读取中…"}</strong></div>
        <Switch label="记录 Git 使用" checked={usage?.enabled ?? snapshot.settings.usageLoggingEnabled} onChange={(enabled) => run("usage-toggle", () => api.setUsageLogging(enabled), enabled ? "使用日志已开启" : "使用日志已关闭").then(load).catch(() => undefined)} />
      </section>
      <div className="audit-note"><strong>只保存脱敏结果</strong><span>不保存原始命令、Token、用户名、查询参数或环境变量。节点检测和自动发现的重定向请求不会出现在这里。</span></div>
      <section className="usage-table">
        <div className="usage-grid usage-head"><span>时间</span><span>操作 / 仓库</span><span>实际线路</span><span>结果</span><span>耗时</span></div>
        {usage?.events.map((event) => (
          <div className="usage-grid usage-row" key={event.id}>
            <time>{new Date(event.occurredAt).toLocaleString("zh-CN", { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" })}</time>
            <div className="usage-repo"><strong>git {event.command}</strong><code title={event.repository}>{event.repository}</code></div>
            <div><span className={`route-badge route-badge--${event.route}`}>{event.route === "accelerated" ? event.nodeName ?? "加速" : event.route === "direct" ? "GitHub 直连" : "其他重写"}</span><small>{event.connectionHost}</small></div>
            <span className={event.succeeded ? "success-text" : "danger-text"}>{event.succeeded ? "成功" : `失败 · ${event.exitCode}`}</span>
            <span>{event.durationMs < 1000 ? `${event.durationMs} ms` : `${(event.durationMs / 1000).toFixed(1)} s`}</span>
          </div>
        ))}
        {usage && !usage.events.length && <div className="empty-state"><strong>还没有实际连接记录</strong><p>保持 GitBoost 在后台运行，然后执行一次 git clone、git fetch 或 git pull。</p></div>}
      </section>
      {usage && <footer className="page-footnote">日志仅保存在本机并自动保留最近 7 天：{usage.storagePath}</footer>}
    </div>
  );
}

function Settings({ snapshot, busy, nodeTestProgress, nodeTestRunning, run, onImport, onOpenMirrorHub }: { snapshot: AppSnapshot; busy: string | null; nodeTestProgress: NodeTestProgress | null; nodeTestRunning: boolean; run: Runner; onImport: () => void; onOpenMirrorHub: () => void }) {
  const [minutes, setMinutes] = useState(snapshot.settings.healthCheckMinutes);
  const [logLevel, setLogLevel] = useState(snapshot.settings.logLevel);
  const [launchAtLogin, setLaunchAtLogin] = useState(snapshot.settings.launchAtLogin);
  const [mcpEnabled, setMcpEnabled] = useState(snapshot.settings.mcpEnabled);
  const [appVersion, setAppVersion] = useState(packageMetadata.version);
  const [noticeOpen, setNoticeOpen] = useState(false);
  useEffect(() => { autostartEnabled().then(setLaunchAtLogin).catch(() => undefined); }, []);
  useEffect(() => { setMcpEnabled(snapshot.settings.mcpEnabled); }, [snapshot.settings.mcpEnabled]);
  useEffect(() => {
    getVersion().then((version) => {
      if (typeof version === "string") setAppVersion(version);
    }).catch(() => undefined);
  }, []);
  const saveNodes = async () => { const path = await save({ defaultPath: "gitboost-nodes.json", filters: [{ name: "JSON", extensions: ["json"] }] }); if (path) await run("export", () => api.exportNodes(path), "自定义节点已导出"); };
  const setAutostart = async (enabled: boolean) => {
    await run("autostart", async () => {
      enabled ? await enableAutostart() : await disableAutostart();
      return api.updateLaunchAtLogin(enabled);
    }, enabled ? "已设为登录时启动" : "已关闭登录时启动");
    setLaunchAtLogin(enabled);
  };
  const setMcp = async (enabled: boolean) => {
    await run("mcp-toggle", () => api.setMcpEnabled(enabled), enabled ? "MCP 服务已开启" : "MCP 服务已关闭");
    setMcpEnabled(enabled);
  };
  return (
    <div className="page">
      <PageHeader eyebrow="本机偏好" title="设置" description="GitBoost 不上传使用数据；节点、健康状态和诊断日志均保存在本机。" actions={<Button tone="primary" busy={busy === "settings-save"} onClick={() => run("settings-save", () => api.updateSettings(minutes, logLevel), "设置已保存").catch(() => undefined)}>保存设置</Button>} />
      <section className="settings-list">
        <div className="setting-row"><div><strong>后台健康检查</strong><p>维护 10 条可用线路；不足时继续检测，找到 10 条后停止。</p></div><select value={minutes} onChange={(event) => setMinutes(Number(event.target.value))}><option value={0}>关闭</option><option value={60}>每小时</option><option value={480}>每 8 小时</option><option value={1440}>每天</option><option value={10080}>每周</option><option value={43200}>每月</option></select></div>
        <div className="setting-row"><div><strong>登录时启动</strong><p>保持托盘运行，以便节点失效后重新选路。</p></div><Switch label="登录时启动" checked={launchAtLogin} onChange={(enabled) => setAutostart(enabled).catch(() => undefined)} /></div>
        <div className="setting-row"><div><strong>MCP 服务</strong><p>允许本机 MCP 客户端通过 http://127.0.0.1:38476/mcp 添加公开仓库。</p></div><Switch label="MCP 服务" checked={mcpEnabled} onChange={(enabled) => setMcp(enabled).catch(() => undefined)} /></div>
        <div className="setting-row"><div><strong>日志级别</strong><p>日志会移除凭据、查询参数和命令环境。</p></div><select value={logLevel} onChange={(event) => setLogLevel(event.target.value as "error" | "info" | "debug")}><option value="error">仅错误</option><option value="info">信息</option><option value="debug">调试</option></select></div>
      </section>
      <CustomNodeSettings snapshot={snapshot} busy={busy} nodeTestProgress={nodeTestProgress} nodeTestRunning={nodeTestRunning} run={run} onImport={onImport} />
      <section className="section-block maintenance"><div className="section-title"><div><h2>数据与恢复</h2><p>恢复只清空 GitBoost 自己的重写规则，不修改仓库 remote。</p></div></div><div className="maintenance-actions"><Button busy={busy === "export"} onClick={() => saveNodes().catch(() => undefined)}>导出自定义节点</Button><Button busy={busy === "clear-logs"} onClick={() => run("clear-logs", api.clearLogs, "本地日志已清理").catch(() => undefined)}>清理日志</Button><Button tone="danger" busy={busy === "restore"} onClick={() => run("restore", api.restoreGitConfig, "GitBoost 配置已恢复为直连").catch(() => undefined)}>恢复 Git 配置</Button></div></section>
      <footer className="about-line">
        <span>GitBoost {appVersion} · macOS / Windows</span>
        <button type="button" onClick={() => setNoticeOpen(true)}>第三方许可</button>
        <span>本地运行 · 无账号 · 无遥测</span>
      </footer>
      {noticeOpen && (
        <Modal title="第三方许可" onClose={() => setNoticeOpen(false)}>
          <p className="license-source">部分节点由 <button type="button" onClick={onOpenMirrorHub} title="打开 MirrorHub 项目仓库">MirrorHub<ExternalLinkIcon /></button> 提供</p>
          <pre className="modal-body license-text" tabIndex={0}>{mirrorHubNotice}</pre>
        </Modal>
      )}
    </div>
  );
}
