import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Sandbox } from "../packages/no-kernel/dist/src/index.js";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

async function main() {
  const originalReadme = readFileSync(join(repoRoot, "README.md"), "utf8");

  const sandbox = await Sandbox.create({
    mounts: {
      "/repo": { type: "overlay", path: repoRoot, maxBytes: 16 * 1024 * 1024 },
      "/tmp": { type: "memory", maxBytes: 8 * 1024 * 1024 },
    },
    cwd: "/repo",
  });

  try {
    // Modify a tracked file and add a new file inside the overlay
    const editRes = await sandbox.exec(
      'echo "\n<!-- edited in memory overlay -->" >> /repo/README.md && echo "new file" > /repo/scratch.txt'
    );
    assert.equal(editRes.exitCode, 0);

    const status = await sandbox.exec("git status");
    assert.equal(status.exitCode, 0);
    console.log("git status inside overlay:\n" + status.stdout.trim());

    const diff = await sandbox.diff();
    console.log("\nsandbox.diff():", diff);
    assert.ok(diff.some((d) => d.path === "/repo/README.md" && d.kind === "modified"));
    assert.ok(diff.some((d) => d.path === "/repo/scratch.txt" && d.kind === "added"));

    // Verify host disk was never touched
    const afterReadme = readFileSync(join(repoRoot, "README.md"), "utf8");
    assert.equal(afterReadme, originalReadme, "host README.md must remain untouched");
    console.log("\nVerified: host disk README.md is completely untouched.");
  } finally {
    await sandbox.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
