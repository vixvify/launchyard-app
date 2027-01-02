import { useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import type { GitBranch, Project, ProjectCommandResult, ProjectInput, Service, ServiceInput, ServiceLogEntry, ServiceStatus } from "@devdeck/shared";
import { getGitBranches, pullProject } from "./lib/tauri/git";
import { getServiceLogs, runProjectCommand } from "./lib/tauri/processes";
import { getTauriErrorMessage } from "./lib/tauri/errors";

export type Notice = { title?: string; message: string; detail?: unknown };

export function describe(error: unknown): string | undefined {
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && "failures" in error && Array.isArray(error.failures)) {
    return error.failures.map(({ service, error }) => `${service}: ${describe(error) ?? "—"}`).join("\n");
  }
  if (error && typeof error === "object" && "message" in error && typeof error.message === "string") return error.message;
  return undefined;
}

export function ErrorNotice({ notice, onDismiss }: { notice: Notice; onDismiss?: () => void }) {
  const detail = describe(notice.detail);
  return <div className="notice" role="alert">
    <div>{notice.title && <strong>{notice.title}</strong>}<p>{notice.message}</p>{detail && detail !== notice.message && <details><summary>รายละเอียดจากระบบ</summary><pre>{detail}</pre></details>}</div>
    {onDismiss && <button aria-label="ปิดข้อความ" onClick={onDismiss}>×</button>}
  </div>;
}

export function Status({ state, dotOnly }: { state?: ServiceStatus; dotOnly?: boolean }) {
  const label = { running: "Running", partial: "Partial", starting: "Starting", stopped: "Stopped", stopping: "Stopping", error: "Error" }[state ?? "stopped"];
  return <span className="status" data-state={state} title={state ? label : "Checking"}><i aria-hidden="true" />{dotOnly ? <span className="sr-only">{state ? label : "Checking"}</span> : state ? label : "Checking"}</span>;
}

export function ProcessOutput({ projectId, service, docker, runtimeError }: { projectId: string; service: Service; docker: boolean; runtimeError?: string }) {
  const [entries, setEntries] = useState<ServiceLogEntry[]>();
  const [notice, setNotice] = useState<Notice>();
  const [follow, setFollow] = useState(true);
  const [dismissed, setDismissed] = useState<string>();
  const viewer = useRef<HTMLDivElement>(null);
  const stream = entries?.map((entry) => entry.message).join("") ?? "";

  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    async function read() {
      let delay = docker ? 2500 : 1000;
      try {
        const response = await getServiceLogs(projectId, service.id);
        if (cancelled) return;
        setEntries(response);
        setNotice(undefined);
        setDismissed(undefined);
      } catch (error) {
        delay = 5000;
        if (!cancelled) setNotice({ title: `${service.name} · อ่าน Logs ไม่สำเร็จ`, message: getTauriErrorMessage(error, "เปิดรายละเอียดเพื่อดูสาเหตุ"), detail: error });
      } finally {
        if (!cancelled) timer = window.setTimeout(() => void read(), delay);
      }
    }
    void read();
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [projectId, service.id, service.name, docker]);

  useEffect(() => {
    if (follow && viewer.current) viewer.current.scrollTop = viewer.current.scrollHeight;
  }, [follow, stream]);

  return <>
    <div className="output-bar"><strong>{service.name}</strong><code>{service.command}</code><label><input type="checkbox" checked={follow} onChange={(event) => setFollow(event.target.checked)} /> Follow</label></div>
    {notice && notice.message !== dismissed && notice.message !== getTauriErrorMessage(runtimeError, "") &&
      <ErrorNotice notice={notice} onDismiss={() => setDismissed(notice.message)} />}
    <div className="console" ref={viewer} tabIndex={0} aria-label={`Process output for ${service.name}`}>
      {entries?.length ? <pre>{entries.map((entry, index) =>
        <span key={index} className={entry.stream === "stderr" ? "stderr" : undefined}>{entry.message}</span>
      )}</pre> : <p className="muted">{notice ? "อ่าน Logs ไม่ได้" : entries ? "ยังไม่มี output" : "กำลังอ่าน output…"}</p>}
    </div>
  </>;
}

export function ProjectTerminal({ project }: { project: Project }) {
  const [command, setCommand] = useState("");
  const [result, setResult] = useState<ProjectCommandResult>();
  const [notice, setNotice] = useState<Notice>();
  const [pending, setPending] = useState(false);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!command.trim() || pending) return;
    setPending(true);
    setNotice(undefined);
    setResult(undefined);
    try {
      setResult(await runProjectCommand(project.id, command.trim()));
    } catch (error) {
      setNotice({ message: getTauriErrorMessage(error, "รันคำสั่งไม่สำเร็จ"), detail: error });
    } finally {
      setPending(false);
    }
  }

  return <>
    <form className="command-line" onSubmit={(event) => void submit(event)}><input aria-label="Project command" value={command} onChange={(event) => setCommand(event.target.value)} placeholder="git status" /><button className="primary" disabled={pending || !command.trim()}>{pending ? "Running…" : "Run"}</button></form>
    {notice && <ErrorNotice notice={notice} onDismiss={() => setNotice(undefined)} />}
    {result && <><div className="output-bar"><code>{result.command}</code><span>{result.exitCode === null ? "Process terminated" : `Exit ${result.exitCode}`}</span></div><pre className="console">{result.stdout}<span className="stderr">{result.stderr}</span>{!result.stdout && !result.stderr && "คำสั่งไม่ได้ส่ง output"}</pre></>}
  </>;
}

function Dialog({ title, pending, onClose, children }: { title: string; pending: boolean; onClose: () => void; children: ReactNode }) {
  const modal = useRef<HTMLDialogElement>(null);
  useEffect(() => { modal.current?.showModal(); }, []);
  return <dialog ref={modal} aria-label={title} onCancel={(event) => { event.preventDefault(); if (!pending) onClose(); }}>
    <header><h2>{title}</h2><button aria-label="Close" disabled={pending} onClick={onClose}>×</button></header>
    {children}
  </dialog>;
}

export function ProjectEditor({ project, onClose, onSave }: { project?: Project; onClose: () => void; onSave: (input: ProjectInput) => Promise<void> }) {
  const [name, setName] = useState(project?.name ?? "");
  const [path, setPath] = useState(project?.path ?? "");
  const [services, setServices] = useState<(ServiceInput & { row: string })[]>(() =>
    (project?.services ?? []).map((service) => ({ ...service, row: service.id })));
  const [pending, setPending] = useState(false);
  const [notice, setNotice] = useState<Notice>();

  function update(index: number, patch: Partial<ServiceInput>) {
    setServices((current) => current.map((service, position) => position === index ? { ...service, ...patch } : service));
  }

  async function chooseFolder() {
    try {
      const folder = await open({ directory: true, multiple: false, title: "Select project folder" });
      if (typeof folder === "string") {
        setPath(folder);
        setName((current) => current || folder.split(/[\\/]/).filter(Boolean).at(-1) || "");
      }
    } catch (error) {
      setNotice({ message: "เปิดตัวเลือกโฟลเดอร์ไม่สำเร็จ", detail: error });
    }
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (pending) return;
    setPending(true);
    setNotice(undefined);
    try {
      await onSave({ name, path, services: services.map(({ id, name, command, cwd, buildCommand, port }) => ({ id, name, command, cwd, buildCommand, port })) });
    } catch (error) {
      setNotice({ message: getTauriErrorMessage(error, "บันทึกโปรเจกต์ไม่สำเร็จ"), detail: error });
    } finally {
      setPending(false);
    }
  }

  return <Dialog title={project ? "Edit project" : "Add project"} pending={pending} onClose={onClose}>
    {notice && <ErrorNotice notice={notice} onDismiss={() => setNotice(undefined)} />}
    <form onSubmit={(event) => void save(event)}>
      <fieldset disabled={pending}>
        <label>Project name<input required value={name} onChange={(event) => setName(event.target.value)} /></label>
        <div className="form-row"><label>Project folder<input required value={path} onChange={(event) => setPath(event.target.value)} /></label><button type="button" onClick={() => void chooseFolder()}>Browse…</button></div>
        <div className="form-heading"><h3>Services</h3><button type="button" onClick={() => setServices((current) => [...current, { row: crypto.randomUUID(), name: "", command: "" }])}>+ Add service</button></div>
        {services.map((service, index) => <fieldset className="service-form" key={service.row}>
          <legend>{service.name || `Service ${index + 1}`}</legend>
          <label>Name<input required value={service.name} onChange={(event) => update(index, { name: event.target.value })} /></label>
          <label>Start command<input required placeholder="npm run dev" value={service.command} onChange={(event) => update(index, { command: event.target.value })} /></label>
          <label>Working directory<input placeholder="Optional · project folder by default" value={service.cwd ?? ""} onChange={(event) => update(index, { cwd: event.target.value })} /></label>
          <label>Port<input type="number" min={1} max={65535} value={service.port ?? ""} onChange={(event) => update(index, { port: event.target.value ? event.target.valueAsNumber : undefined })} /></label>
          <label>Docker build command<input placeholder="Optional · docker compose build" value={service.buildCommand ?? ""} onChange={(event) => update(index, { buildCommand: event.target.value })} /></label>
          <button className="danger" type="button" onClick={() => setServices((current) => current.filter((_, position) => position !== index))}>Remove service</button>
        </fieldset>)}
      </fieldset>
      <footer><button type="button" disabled={pending} onClick={onClose}>Cancel</button><button className="primary" disabled={pending}>{pending ? "Saving…" : "Save project"}</button></footer>
    </form>
  </Dialog>;
}

export function PullDialog({ project, onClose, onPull }: { project: Project; onClose: () => void; onPull: (work: () => Promise<void>) => Promise<void> }) {
  const [branches, setBranches] = useState<GitBranch[]>();
  const [branch, setBranch] = useState("");
  const [notice, setNotice] = useState<Notice>();
  const [pending, setPending] = useState(false);
  const [output, setOutput] = useState<string>();
  useEffect(() => {
    let cancelled = false;
    void getGitBranches(project.id).then((next) => {
      if (!cancelled) {
        setBranches(next);
        setBranch(next.find((item) => item.current)?.name ?? next[0]?.name ?? "");
      }
    }).catch((error: unknown) => {
      if (!cancelled) { setBranches([]); setNotice({ message: getTauriErrorMessage(error, "โหลด Git branch ไม่สำเร็จ"), detail: error }); }
    });
    return () => { cancelled = true; };
  }, [project.id]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!branch || pending) return;
    setPending(true);
    setNotice(undefined);
    setOutput(undefined);
    try {
      await onPull(async () => { setOutput((await pullProject(project.id, branch)).output); });
    } catch (error) {
      setNotice({ message: getTauriErrorMessage(error, "Git pull ไม่สำเร็จ"), detail: error });
    } finally {
      setPending(false);
    }
  }

  return <Dialog title={`Git pull · ${project.name}`} pending={pending} onClose={onClose}>
    {notice && <ErrorNotice notice={notice} onDismiss={() => setNotice(undefined)} />}
    <form onSubmit={(event) => void submit(event)}>
      <label>Branch on origin<select disabled={pending || !branches?.length} value={branch} onChange={(event) => setBranch(event.target.value)}>
        {!branches?.length && <option value="">{branches ? "ไม่พบ branch" : "กำลังโหลด…"}</option>}
        {branches?.map((item) => <option key={item.name} value={item.name}>{item.name}{item.current ? " (current)" : ""}</option>)}
      </select></label>
      {output !== undefined && <pre className="console">{output || "Pull สำเร็จ"}</pre>}
      <footer><button type="button" disabled={pending} onClick={onClose}>Close</button><button className="primary" disabled={pending || !branch}>{pending ? "Pulling…" : "Pull"}</button></footer>
    </form>
  </Dialog>;
}
