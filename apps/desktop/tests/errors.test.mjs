import assert from "node:assert/strict";
import test from "node:test";
import { getTauriErrorMessage as explain } from "../src/lib/tauri/errors.ts";

test("one diagnosis per failed service, without interpreting command text", () => {
  const result = explain({
    code: "service_failures",
    failures: [
      { service: "Cache", error: { message: "Docker is not available: failed to connect to the docker API" } },
      { service: "Web", error: { message: "Port 5173 is already being used." } },
      { service: "API", error: { message: "Process exited (exit code: 17)." } }
    ]
  }, "fallback");
  assert.match(result, /Cache: .*Docker Engine/);
  assert.match(result, /Web: .*5173/);
  assert.match(result, /API: .*17.*Logs/);
});

test("Docker diagnostics distinguish absent container, missing CLI, and daemon", () => {
  assert.match(explain("Error response from daemon: No such container: sample-db", ""), /sample-db/);
  assert.match(explain("Executable not found on PATH: docker.exe", ""), /docker.exe/);
  assert.match(explain("Docker is not available: npipe: connection failed", ""), /Docker Engine/);
  assert.doesNotMatch(explain("Error response from daemon: permission denied", ""), /Docker Engine/);
});

test("unknown causes use a contextual fallback, not a guessed reason", () => {
  assert.equal(explain({ code: "command_failed", message: "unexpected failure" }, "ดู Build output"), "ดู Build output");
  assert.match(explain("Missing environment variable: TOOLS", ""), /TOOLS/);
  assert.match(explain("Executable not found on PATH: yarn", ""), /yarn/);
});
