import { listen } from "@tauri-apps/api/event";
import type { ServiceStatusEvent } from "@devdeck/shared";

export function subscribeToServiceStatus(onStatus: (event: ServiceStatusEvent) => void) {
  return listen<ServiceStatusEvent>("service:status", (event) => onStatus(event.payload));
}
