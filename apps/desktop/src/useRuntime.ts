import { useCallback, useEffect, useRef, useState } from "react";
import type { Project, ProjectRuntimeState, ServiceRuntimeState, ServiceStatus } from "@devdeck/shared";
import { subscribeToServiceStatus } from "./lib/tauri/events";
import { getProjectRuntime } from "./lib/tauri/processes";
import type { Notice } from "./Workspace";

const priority: ServiceStatus[] = ["error", "partial", "stopping", "starting", "running"];

function mergeService(current: ProjectRuntimeState | undefined, projectId: string, update: ServiceRuntimeState): ProjectRuntimeState {
  const services = { ...current?.services, [update.serviceId]: update };
  const status = priority.find((value) => Object.values(services).some((item) => item.status === value));
  return { projectId, services, status: status ?? "stopped" };
}

export function useRuntime(projects: Project[]) {
  const [states, setStates] = useState<Record<string, ProjectRuntimeState>>({});
  const [runtimeNotice, setRuntimeNotice] = useState<Notice>();
  const inFlight = useRef(new Map<string, { outdated: boolean }>());

  const refreshProject = useCallback(async (id: string, invalidate = false) => {
    const requests = inFlight.current;
    const pending = requests.get(id);
    if (pending) {
      if (invalidate) pending.outdated = true;
      return;
    }
    // A status event during a slow Compose probe invalidates the whole snapshot.
    // Coalesce further events into one follow-up read for this project.
    const request = { outdated: false };
    requests.set(id, request);
    try {
      do {
        request.outdated = false;
        const result = await getProjectRuntime(id);
        if (requests.get(id) !== request) return;
        if (!request.outdated) setStates((current) => ({ ...current, [id]: result }));
      } while (request.outdated);
    } catch (error) {
      if (requests.get(id) === request) {
        setRuntimeNotice({ message: "โหลดสถานะ service ไม่สำเร็จ", detail: error });
      }
    } finally {
      if (requests.get(id) === request) requests.delete(id);
    }
  }, []);

  const accept = useCallback((id: string, result: ProjectRuntimeState | ServiceRuntimeState) => {
    const pending = inFlight.current.get(id);
    if (pending) pending.outdated = true;
    setStates((current) => ({
      ...current,
      [id]: "services" in result ? result : mergeService(current[id], id, result)
    }));
  }, []);

  useEffect(() => {
    const requests = inFlight.current;
    const ids = new Set(projects.map((project) => project.id));
    setStates((current) => Object.fromEntries(Object.entries(current).filter(([id]) => ids.has(id))));
    setRuntimeNotice(undefined);
    const refresh = () => ids.forEach((id) => void refreshProject(id));
    refresh();
    const timer = window.setInterval(refresh, 4500);
    let cancelled = false;
    let stop: (() => void) | undefined;
    void subscribeToServiceStatus((event) => {
      if (cancelled || !ids.has(event.projectId)) return;
      const { projectId, serviceId, status, pid, error } = event;
      accept(projectId, { serviceId, status, pid, error });
      if (status === "stopped" || status === "error") void refreshProject(projectId, true);
    }).then((unsubscribe) => {
      if (cancelled) unsubscribe();
      else stop = unsubscribe;
    }).catch(() => {
      if (!cancelled) setRuntimeNotice({ message: "รับสถานะทันทีไม่ได้ กำลังตรวจสถานะเป็นระยะ" });
    });
    return () => {
      cancelled = true;
      stop?.();
      requests.clear();
      window.clearInterval(timer);
    };
  }, [projects, accept, refreshProject]);

  return { runtime: Object.values(states), runtimeNotice, setRuntimeNotice, accept, refreshProject };
}
