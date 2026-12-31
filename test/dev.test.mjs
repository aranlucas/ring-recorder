import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it, onTestFinished } from "vitest";

it.each([0, 1])("keeps the token private and removes it after cargo exits %i", (exit) => {
  const dir = mkdtempSync(join(tmpdir(), "recorder dev "));
  onTestFinished(() => rmSync(dir, { recursive: true, force: true }));

  // Exercise the real wrapper without starting the recorder or contacting Home Assistant.
  writeFileSync(
    join(dir, "cargo"),
    `#!/bin/sh
set -eu
test "$*" = "run --locked -- front_door"
test "$(cat "$HA_TOKEN_FILE")" = "fixture token"
test -n "$(find "$HA_TOKEN_FILE" -perm 600)"
printf '%s' "$HA_TOKEN_FILE"
exit ${exit}
`,
    { mode: 0o700 },
  );
  const result = spawnSync("sh", ["scripts/dev.sh", "front_door"], {
    encoding: "utf8",
    env: { PATH: dir + ":/usr/bin:/bin", TMPDIR: dir, HA_TOKEN: "fixture token" },
  });

  expect(result.status).toBe(exit);
  expect(result.stderr).toBe("");
  expect(result.stdout).toMatch(/\/ha-token$/);
  expect(existsSync(result.stdout)).toBe(false);
});
