type TauriErrorPayload = {
  code?: string;
  message?: string;
  failures?: { service: string; error: unknown }[];
};

const errorByCode: Record<string, string> = {
  project_not_found: "ไม่พบโปรเจกต์นี้ในรายการ",
  service_not_found: "ไม่พบ service นี้ในโปรเจกต์",
  invalid_project: "ข้อมูลโปรเจกต์ไม่ถูกต้อง กรุณาตรวจสอบชื่อและโฟลเดอร์",
  invalid_service: "ข้อมูล service ไม่ถูกต้อง กรุณาตรวจสอบชื่อและคำสั่ง",
  invalid_command: "กรุณาระบุคำสั่งที่ต้องการรัน",
  port_in_use: "พอร์ตนี้ถูกใช้งานอยู่แล้ว กรุณาปิดโปรแกรมที่ใช้พอร์ตนี้ก่อน",
  process_already_running: "service นี้กำลังทำงานอยู่แล้ว",
  process_still_stopping: "service นี้กำลังหยุดอยู่ กรุณารอสักครู่แล้วลองใหม่",
  docker_not_available: "ติดต่อ Docker Engine ไม่ได้ เปิด Docker Desktop แล้วรอให้ Engine พร้อมก่อนลองใหม่",
  io_error: "ระบบไม่สามารถอ่านหรือเขียนไฟล์ที่ต้องใช้ได้",
  storage_error: "ไม่สามารถบันทึกข้อมูล Launchyard ได้",
};

function extractError(error: unknown): TauriErrorPayload {
  if (typeof error === "string") {
    return { message: error };
  }

  if (error instanceof Error) {
    return { message: error.message };
  }

  if (typeof error === "object" && error !== null) {
    const payload = error as TauriErrorPayload;
    return {
      failures: Array.isArray(payload.failures) ? payload.failures : undefined,
      code: typeof payload.code === "string" ? payload.code : undefined,
      message: typeof payload.message === "string" ? payload.message : undefined
    };
  }

  return {};
}

function translateMessage(message: string | undefined, fallback: string) {
  if (!message) {
    return fallback;
  }

  const normalized = message.toLowerCase();
  if (normalized.includes("only some requested containers")) {
    return "รันได้บางตัว กด Stop เพื่อหยุดตัวที่รันอยู่ หรือ Restart เพื่อลองใหม่ทั้งกลุ่ม";
  }
  if (normalized.includes("no requested containers")) {
    return "Container หยุดหลังเปิด ตรวจสาเหตุใน Logs";
  }
  const container = message.match(/no such (?:container|object):?\s+([\w.-]+)/i)?.[1];
  if (container) return `ไม่พบ container “${container}” ตรวจชื่อใน Docker และสร้าง container ก่อนใช้ docker start`;
  const variable = message.match(/missing environment variable: (\w+)/i)?.[1];
  if (variable) return `ไม่พบตัวแปร ${variable} ที่ใช้ระบุโปรแกรม ตรวจ path ใน Edit project`;
  const program = message.match(/^executable not found on PATH: (.+)$/i)?.[1];
  if (program) return `ไม่พบโปรแกรม “${program}” ตรวจตำแหน่งไฟล์หรือ PATH แล้วเปิด Launchyard ใหม่`;
  if (normalized.includes("git was not found on path")) return "ไม่พบ Git ใน PATH ตรวจการติดตั้ง Git แล้วเปิด Launchyard ใหม่";
  if (normalized.includes("no active node.js version")) return "ยังไม่ได้เลือกเวอร์ชัน Node.js ใน nvm เลือกเวอร์ชันที่ใช้กับโปรเจกต์แล้วลองใหม่";
  if (normalized.includes("missing program after &")) return "ต้องระบุชื่อโปรแกรมหรือ path หลังเครื่องหมาย &";
  if (normalized.includes("no configuration file provided")) return "ไม่พบไฟล์ Compose ในโฟลเดอร์ที่รัน ตรวจ Working directory หรือระบุไฟล์ด้วย -f";
  if (normalized.includes("no port specified")) return "Docker Compose ไม่ได้รับหมายเลขพอร์ต ตรวจค่า ports และตัวแปรที่ใช้ในไฟล์ Compose";
  if (/container is still running/i.test(message)) return "Container ยังทำงานอยู่หลังสั่งหยุด ตรวจสถานะใน Docker แล้วลอง Stop อีกครั้ง";
  const port = message.match(/port\s+(\d+)/i)?.[1];
  if (port && (normalized.includes("already being used") || normalized.includes("address already in use"))) {
    return `พอร์ต ${port} มีโปรแกรมอื่นใช้อยู่ เปลี่ยนพอร์ตหรือหยุดโปรแกรมนั้นก่อน`;
  }
  if (/npipe:|cannot connect to the docker daemon|failed to connect to the docker api|docker is not available/i.test(message)) {
    return "ติดต่อ Docker Engine ไม่ได้ เปิด Docker Desktop แล้วรอให้ Engine พร้อมก่อนลองใหม่";
  }
  if (normalized.includes("not a git repository")) {
    return "โฟลเดอร์นี้ไม่ใช่ Git repository จึงใช้คำสั่ง Git ไม่ได้";
  }
  if (normalized.includes("your local changes") || normalized.includes("would be overwritten")) {
    return "มีไฟล์ที่แก้ไขในเครื่องและอาจถูกเขียนทับ กรุณา commit หรือเก็บการเปลี่ยนแปลงก่อน Pull";
  }
  if (normalized.includes("could not resolve host") || normalized.includes("unable to access")) {
    return "เชื่อมต่อ remote ไม่ได้ กรุณาตรวจสอบอินเทอร์เน็ตหรือ URL ของ Git remote";
  }
  if (normalized.includes("not recognized") || normalized.includes("command not found") || normalized.includes("executable not found") || normalized.includes("no such file or directory")) {
    return "ไม่พบคำสั่งที่ต้องใช้ กรุณาตรวจสอบว่าติดตั้งเครื่องมือนั้นและเพิ่มไว้ใน PATH แล้ว";
  }
  if (normalized.includes("permission denied")) {
    return "ไม่มีสิทธิ์เข้าถึงไฟล์ โฟลเดอร์ หรือ process ที่กำลังจัดการ";
  }
  if (normalized.includes("working directory does not exist")) {
    return "ไม่พบโฟลเดอร์ที่ใช้รัน ตรวจสอบ Project folder และ Working directory ใน Edit project";
  }
  if (normalized.includes("process exited")) {
    const code = message.match(/(?:exit code|exit status):?\s*(-?\d+)/i)?.[1];
    return `โปรแกรมปิดตัวเอง${code ? " (exit code " + code + ")" : ""} เปิด Logs เพื่อดูข้อความก่อนปิด`;
  }
  if (normalized.includes("timed out")) {
    return "คำสั่งใช้เวลานานเกินกำหนด ตรวจสอบสถานะแล้วลองใหม่";
  }
  if (normalized.includes("unclosed quote")) {
    return "ตรวจสอบเครื่องหมายคำพูดในคำสั่งให้ครบคู่";
  }
  if (normalized.includes("invalid project path") || normalized.includes("project directory does not exist")) {
    return "ไม่พบโฟลเดอร์โปรเจกต์ กรุณาตรวจสอบ path อีกครั้ง";
  }

  return fallback;
}

export function getTauriErrorMessage(error: unknown, fallback: string): string {
  const payload = extractError(error);
  if (payload.failures?.length) {
    return payload.failures.map(({ service, error }): string =>
      `${service}: ${getTauriErrorMessage(error, "ดูรายละเอียดของ service นี้")}`
    ).join("\n");
  }
  return translateMessage(payload.message, "") || (payload.code && errorByCode[payload.code]) || fallback;
}
