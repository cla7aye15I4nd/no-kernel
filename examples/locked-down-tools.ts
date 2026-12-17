import assert from "node:assert/strict";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Sandbox } from "../packages/no-kernel/dist/src/index.js";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

async function main() {
  const sandbox = await Sandbox.create({
    mounts: {
      "/repo": { type: "host-ro", path: repoRoot },
    },
    cwd: "/repo",
    tools: {
      coreutils: ["ls", "cat", "head", "wc"],
      rg: true,
      jq: false,
      git: false,
      js: false,
    },
  });

  try {
    const allowed = await sandbox.exec("rg 'no-kernel' README.md | head -n 3");
    assert.equal(allowed.exitCode, 0);
    console.log("Allowed rg + head succeeded:\n" + allowed.stdout.trim());

    for (const cmd of ["git log", 'js -e "1+1"', "jq . README.md", "rm /repo/README.md"]) {
      const r = await sandbox.exec(cmd);
      assert.equal(r.exitCode, 127, `expected 127 for disabled command: ${cmd}`);
      console.log(`Disabled '${cmd}' -> exit=${r.exitCode}, stderr=${r.stderr.trim()}`);
    }
  } finally {
    await sandbox.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
