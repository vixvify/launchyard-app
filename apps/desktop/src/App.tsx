import { useCallback, useEffect, useRef, useState } from "react";
import type { Project, ProjectInput, ProjectRuntimeState, Service } from "@devdeck/shared";
import { addProject, getProjects, removeProject, reorderProjects, updateProject } from "./lib/tauri/projects";
import { buildService, getRuntime, restartService, startProject, startService, stopProject, stopService } from "./lib/tauri/processes";
import { getTauriErrorMessage } from "./lib/tauri/errors";
import { subscribeToServiceStatus } from "./lib/tauri/events";
import { openServiceUrl } from "./lib/tauri/system";
import { Home } from "./Home";
import { ErrorNotice, ProcessOutput, ProjectEditor, ProjectTerminal, PullDialog, Status, type Notice } from "./Workspace";

type Operation = { id: number; time: string; label: string; project: string; result: "pending" | "done" | "failed" };
type OutputTab = "logs" | "terminal" | "activity" | "build";
type ServiceAction = "start" | "stop" | "restart" | "build";

const serviceActions = { start: startService, stop: stopService, restart: restartService };
const actionLabels = { start: "Start", stop: "Stop", restart: "Restart", build: "Build" };

export function App() {
  const [projects, setProjects] = useState<Project[]>([]);
  const [projectId, setProjectId] = useState("");
  const [serviceId, setServiceId] = useState("");
  const [runtime, setRuntime] = useState<ProjectRuntimeState[]>([]);
  const [loading, setLoading] = useState(true);
  const [notice, setNotice] = useState<Notice>();
  const [runtimeNotice, setRuntimeNotice] = useState<Notice>();
  const [editor, setEditor] = useState<"new" | Project>();
  const [pullOpen, setPullOpen] = useState(false);
  const [busy, setBusy] = useState("");
  const [tab, setTab] = useState<OutputTab>("logs");
  const [buildOutput, setBuildOutput] = useState<{ projectId: string; service: string; text: string }>();
  const [history, setHistory] = useState<Operation[]>([]);
  const operation = useRef(0);
  const activeOperation = useRef(false);
  const runtimeRequest = useRef<Promise<void> | null>(null);

  const project = projects.find((item) => item.id === projectId);
  const projectRuntime = runtime.find((item) => item.projectId === projectId);
  const service = project?.services.find((item) => item.id === serviceId) ?? project?.services[0];
  const projectIndex = projects.findIndex((item) => item.id === projectId);

  const refreshRuntime = useCallback(() => {
    if (!runtimeRequest.current) {
      runtimeRequest.current = getRuntime().then((next) => {
        setRuntime(next);
        setRuntimeNotice(undefined);
      }).catch((error: unknown) => {
        setRuntimeNotice({ message: "โหลดสถานะ service ไม่สำเร็จ", detail: error });
      }).finally(() => { runtimeRequest.current = null; });
    }
    return runtimeRequest.current;
  }, []);

  const loadProjects = useCallback(async () => {
    setLoading(true);
    try {
      const next = await getProjects();
      setProjects(next);
      setProjectId((current) => next.some((item) => item.id === current) ? current : "");
    } catch (error) {
      setNotice({ message: "โหลดโปรเจกต์ไม่สำเร็จ", detail: error });
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadProjects();
    void refreshRuntime();
    const timer = window.setInterval(() => void refreshRuntime(), 3500);
    let cancelled = false;
    let cleanup: (() => void) | undefined;
    void subscribeToServiceStatus(() => {
      if (!cancelled) void refreshRuntime();
    }).then((unsubscribe) => {
      if (cancelled) unsubscribe();
      else cleanup = unsubscribe;
    }).catch(() => { /* Snapshot polling remains available. */ });
    return () => {
      cancelled = true;
      cleanup?.();
      window.clearInterval(timer);
    };
  }, [loadProjects, refreshRuntime]);

  function selectProject(id: string) {
    setProjectId(id);
    setServiceId("");
    setTab("logs");
    setNotice(undefined);
  }

  async function perform(label: string, work: () => Promise<unknown>, report = true, name = project?.name ?? "") {
    if (activeOperation.current) return;
    activeOperation.current = true;
    const id = ++operation.current;
    setBusy(label);
    setNotice(undefined);
    const time = new Date().toLocaleTimeString();
    setHistory((current) => [{ id, time, label, project: name, result: "pending" as const }, ...current].slice(0, 100));
    try {
      await work();
      setHistory((current) => current.map((entry) => entry.id === id ? { ...entry, result: "done" } : entry));
    } catch (error) {
      setHistory((current) => current.map((entry) => entry.id === id ? { ...entry, result: "failed" } : entry));
      if (!report) throw error;
      setNotice({ message: getTauriErrorMessage(error, "ทำรายการไม่สำเร็จ"), detail: error });
    } finally {
      void refreshRuntime();
      activeOperation.current = false;
      setBusy("");
    }
  }

  function runService(target: Service, action: ServiceAction) {
    if (!project) return;
    setServiceId(target.id);
    setTab(action === "build" ? "build" : "logs");
    void perform(`${actionLabels[action]} ${target.name}`, async () => {
      if (action === "build") {
        setBuildOutput(undefined);
        const result = await buildService(project.id, target.id);
        setBuildOutput({ projectId: project.id, service: target.name, text: result.output });
      } else {
        await serviceActions[action](project.id, target.id);
      }
    });
  }

  async function saveProject(input: ProjectInput) {
    const editing = editor !== "new" ? editor : undefined;
    await perform(editing ? "Save project" : "Add project", async () => {
      const saved = editing ? await updateProject(editing.id, input) : await addProject(input);
      setProjects((current) => editing
        ? current.map((item) => item.id === saved.id ? saved : item)
        : [...current, saved]);
      if (!editing) selectProject(saved.id);
      setEditor(undefined);
    }, false, input.name);
  }

  function moveProject(offset: number) {
    if (!project || !projects[projectIndex + offset]) return;
    const ids = projects.map((item) => item.id);
    [ids[projectIndex], ids[projectIndex + offset]] = [ids[projectIndex + offset], ids[projectIndex]];
    void perform("Move project", async () => setProjects(await reorderProjects(ids)));
  }

  function deleteProject() {
    if (!project || !window.confirm(`นำ “${project.name}” ออกจาก Launchyard? ไฟล์ในโฟลเดอร์จะยังอยู่`)) return;
    void perform("Remove project", async () => {
      await removeProject(project.id);
      const remaining = projects.filter((item) => item.id !== project.id);
      setProjects(remaining);
      selectProject("");
    });
  }

  return (
    <div className="deck">
      <aside className="rail">
        <div className="brand"><span aria-hidden="true">▰</span> Launchyard</div>
        <nav className="home-nav" aria-label="Workspace">
          <button className="project-link" aria-current={!project ? "page" : undefined} onClick={() => selectProject("")}>Home</button>
        </nav>
        <div className="rail-heading"><h2>Projects</h2><button title="Add project" aria-label="Add project" className="icon-button" onClick={() => setEditor("new")} disabled={!!busy}>+</button></div>
        <nav aria-label="Projects">
          {loading && <p className="muted px-3">กำลังโหลด…</p>}
          {projects.map((item) => (
            <button className="project-link" key={item.id} aria-current={projectId === item.id ? "page" : undefined} onClick={() => selectProject(item.id)}>
              <span>{item.name}</span><Status state={runtime.find((entry) => entry.projectId === item.id)?.status} dotOnly />
            </button>
          ))}
        </nav>
        {project && <div className="rail-footer"><button aria-label="Move selected project up" title="Move up" onClick={() => moveProject(-1)} disabled={!!busy || projectIndex < 1}>↑</button><button aria-label="Move selected project down" title="Move down" onClick={() => moveProject(1)} disabled={!!busy || projectIndex === projects.length - 1}>↓</button></div>}
      </aside>
      <main className="desk">
        <header className="topbar"><span>{project ? "Workspace / " + project.name : "Workspace"}</span><div className="flex items-center gap-3"><span className="busy" role="status">{busy ? `${busy}…` : ""}</span><button onClick={() => { setNotice(undefined); void loadProjects(); void refreshRuntime(); }} disabled={!!busy || loading}>Refresh</button></div></header>
        {notice && <ErrorNotice notice={notice} onDismiss={() => setNotice(undefined)} />}
        {runtimeNotice && <ErrorNotice notice={runtimeNotice} onDismiss={() => setRuntimeNotice(undefined)} />}
        {project ? <>
          <section className="project-header">
            <div className="min-w-0"><h1>{project.name}</h1><p className="path" title={project.path}>{project.path}</p></div>
            <div className="actions"><button disabled={!!busy} onClick={() => setEditor(project)}>Edit project</button><button disabled={!!busy} onClick={() => setPullOpen(true)}>Git pull</button><button className="danger" disabled={!!busy} onClick={deleteProject}>Remove</button></div>
          </section>
          <section className="services" aria-labelledby="services-title">
            <div className="section-bar"><h2 id="services-title">Services <span>{project.services.length}</span></h2><div className="actions"><button className="primary" disabled={!!busy || !project.services.length} onClick={() => void perform("Start all", () => startProject(project.id))}>Start all</button><button disabled={!!busy || !project.services.length} onClick={() => void perform("Stop all", () => stopProject(project.id))}>Stop all</button></div></div>
            {project.services.length ? <div className="service-scroll"><table><thead><tr><th>Service</th><th>Status</th><th>Address</th><th>Controls</th></tr></thead><tbody>
              {project.services.map((item) => {
                const status = projectRuntime?.services[item.id];
                const running = status?.status === "running";
                const changing = status?.status === "starting" || status?.status === "stopping";
                const port = item.port ?? status?.detectedPort;
                return <tr key={item.id} data-selected={tab === "logs" && service?.id === item.id}>
                  <td><button className="service-name" onClick={() => { setServiceId(item.id); setTab("logs"); }}>{item.name}</button><code className="service-command" title={item.command}>{item.command}</code></td>
                  <td><Status state={status?.status} />{status?.error && <details className="service-error"><summary>รายละเอียด</summary><p>{status.error}</p></details>}</td>
                  <td>{port ? <button className="address" disabled={!running || (!!item.port && status?.portStatus !== "listening")} onClick={() => void openServiceUrl(port).catch((error: unknown) => setNotice({ message: "เปิดเบราว์เซอร์ไม่สำเร็จ", detail: error }))}>localhost:{port} ↗</button> : <span className="muted">—</span>}</td>
                  <td><div className="actions"><button disabled={!!busy || changing} onClick={() => runService(item, running || status?.pid ? "stop" : "start")}>{running || status?.pid ? "Stop" : "Start"}</button><button disabled={!!busy || changing || !running} onClick={() => runService(item, "restart")}>Restart</button><button disabled={!!busy} onClick={() => runService(item, "build")}>Build</button><button aria-pressed={tab === "logs" && service?.id === item.id} onClick={() => { setServiceId(item.id); setTab("logs"); }}>Logs</button></div></td>
                </tr>;
              })}
            </tbody></table></div> : <div className="empty">ยังไม่มี service <button onClick={() => setEditor(project)} disabled={!!busy}>เพิ่ม service</button></div>}
          </section>
          <section className="output" aria-label="Output">
            <div className="tabs" aria-label="Output views">
              {([["logs", "Logs"], ["terminal", "Command"], ["activity", "Activity"], ["build", "Build output"]] as const).map(([value, label]) =>
                <button key={value} aria-pressed={tab === value} onClick={() => setTab(value)}>{label}</button>
              )}
            </div>
            {tab === "logs" && (service ? <ProcessOutput
              key={`${project.id}:${service.id}`}
              projectId={project.id}
              service={service}
              docker={projectRuntime?.services[service.id]?.mode === "docker"}
            /> : <div className="empty">เพิ่ม service เพื่อดู output</div>)}
            <div hidden={tab !== "terminal"}><ProjectTerminal key={project.id} project={project} /></div>
            {tab === "activity" && <><div className="output-bar"><span>Recent actions</span><button disabled={!history.length || !!busy} onClick={() => setHistory([])}>Clear</button></div><div className="activity-list">{history.length ? history.map((entry) =>
              <div key={entry.id}><span>{entry.label}<small>{entry.project} · {entry.time}</small></span><span className="muted">{({ pending: "กำลังทำงาน", done: "เสร็จ", failed: "ไม่สำเร็จ" })[entry.result]}</span></div>
            ) : <div className="empty">ยังไม่มีประวัติการสั่งงาน</div>}</div></>}
            {tab === "build" && (buildOutput?.projectId === project.id ? <><div className="output-bar">{buildOutput.service}</div><pre className="console">{buildOutput.text || "คำสั่ง build ไม่ได้ส่ง output"}</pre></> : <div className="empty">{busy.startsWith("Build") ? "กำลัง build…" : "กด Build ที่ service เพื่อดูผล"}</div>)}
          </section>
        </> : <Home projects={projects} runtime={runtime} loading={loading} busy={!!busy} onAdd={() => setEditor("new")} onSelect={selectProject} />}
      </main>
      {editor && <ProjectEditor project={editor === "new" ? undefined : editor} onClose={() => setEditor(undefined)} onSave={saveProject} />}
      {pullOpen && project && <PullDialog project={project} onClose={() => setPullOpen(false)} onPull={(work) => perform("Git pull", work, false)} />}
    </div>
  );
}
