import type { Project, ProjectRuntimeState } from "@devdeck/shared";
import { Status } from "./Workspace";

type HomeProps = {
  projects: Project[];
  runtime: ProjectRuntimeState[];
  loading: boolean;
  busy: boolean;
  onAdd: () => void;
  onSelect: (id: string) => void;
};

export function Home({ projects, runtime, loading, busy, onAdd, onSelect }: HomeProps) {
  const runtimeByProject = new Map(runtime.map((entry) => [entry.projectId, entry]));
  const services = projects.flatMap((project) => project.services.map((service) =>
    runtimeByProject.get(project.id)?.services[service.id],
  ));
  const running = services.filter((service) => service?.status === "running").length;
  const errors = services.filter((service) => service?.status === "error" || service?.status === "partial").length;
  const checking = services.some((service) => !service);

  return (
    <section className="home" aria-labelledby="home-title">
      <div className="home-header">
        <h1 id="home-title">Home</h1>
        <button className="primary" disabled={busy || loading} onClick={onAdd}>+ Add project</button>
      </div>

      <dl className="home-totals">
        <div><dt>Projects</dt><dd>{loading ? "—" : projects.length}</dd></div>
        <div><dt>Running services</dt><dd>{loading || checking ? "—" : running}<small>{services.length ? ` / ${services.length}` : ""}</small></dd></div>
        <div><dt>Service errors</dt><dd className={errors ? "home-error-count" : undefined}>{loading || checking ? "—" : errors}</dd></div>
      </dl>

      <div className="home-projects" aria-labelledby="home-projects-title">
        <div className="section-bar"><h2 id="home-projects-title">Projects</h2></div>
        {loading && !projects.length ? <p className="empty">กำลังโหลดโปรเจกต์…</p>
          : !projects.length ? <p className="empty">ยังไม่มีโปรเจกต์ใน Launchyard</p>
          : <ul>
            {projects.map((project) => {
              const state = runtimeByProject.get(project.id);
              const active = project.services.filter((service) => state?.services[service.id]?.status === "running").length;
              return (
                <li key={project.id}>
                  <button className="home-project" onClick={() => onSelect(project.id)}>
                    <span className="home-project-label">
                      <strong>{project.name}</strong>
                      <code title={project.path}>{project.path}</code>
                    </span>
                    <span className="home-project-count">{state ? active : "—"} / {project.services.length} running</span>
                    <Status state={state?.status} />
                    <span className="muted" aria-hidden="true">›</span>
                  </button>
                </li>
              );
            })}
          </ul>}
      </div>
    </section>
  );
}
