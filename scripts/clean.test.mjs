import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFile, lstat, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";

test("cleans generated files from the script's project root and can run repeatedly", async (t) => {
  const workspace = await mkdtemp(path.join(os.tmpdir(), "gitboost clean "));
  t.after(() => rm(workspace, { recursive: true, force: true }));
  const projectRoot = path.join(workspace, "project with spaces");
  const scriptPath = path.join(projectRoot, "scripts/clean.mjs");
  await mkdir(path.dirname(scriptPath), { recursive: true });
  await copyFile(new URL("./clean.mjs", import.meta.url), scriptPath);

  const generated = [
    "dist/assets/app.js",
    "target/debug/app",
    "native/GitBoost",
    "packages/GitBoost.dmg",
    "iced-screens/Overview.png",
    "src-tauri/target/release/bundle/app.dmg",
    "test-results/.last-run.json",
    "playwright-report/index.html",
    "node_modules/.vite/deps/cache.js",
    "node_modules/.vite-temp/config.mjs",
    ".DS_Store",
    "src-tauri/.DS_Store",
  ];
  const preserved = [
    "src/main.rs",
    "Cargo.lock",
    "rust-toolchain.toml",
    "src/main.tsx",
    "src-tauri/src/main.rs",
    "src-tauri/Cargo.lock",
    "docs/report.md",
    "node_modules/react/package.json",
    "node_modules/.package-lock.json",
    "package-lock.json",
    ".git/config",
    ".idea/workspace.xml",
    ".agents/config.json",
    ".codex/config.toml",
    "PRODUCT.md",
    "TODO.md",
  ];
  for (const relativePath of [...generated, ...preserved]) {
    const filePath = path.join(projectRoot, relativePath);
    await mkdir(path.dirname(filePath), { recursive: true });
    await writeFile(filePath, relativePath);
  }
  await mkdir(path.join(workspace, "dist"));
  const outsideFile = path.join(workspace, "dist/keep.txt");
  await writeFile(outsideFile, "outside project");

  const result = spawnSync(process.execPath, [scriptPath], { cwd: workspace, encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
  for (const relativePath of generated) {
    await assert.rejects(lstat(path.join(projectRoot, relativePath)), { code: "ENOENT" });
  }
  for (const relativePath of preserved) {
    assert.equal(await readFile(path.join(projectRoot, relativePath), "utf8"), relativePath);
  }
  assert.equal(await readFile(outsideFile, "utf8"), "outside project");

  const repeated = spawnSync(process.execPath, [scriptPath], { cwd: workspace, encoding: "utf8" });
  assert.equal(repeated.status, 0, repeated.stderr);
  assert.match(repeated.stdout, /没有需要清理/);
});

test("does not follow symbolic links in cleanup targets or their parent directories", async (t) => {
  const workspace = await mkdtemp(path.join(os.tmpdir(), "gitboost-clean-links-"));
  t.after(() => rm(workspace, { recursive: true, force: true }));
  const projectRoot = path.join(workspace, "project");
  const scriptPath = path.join(projectRoot, "scripts/clean.mjs");
  const outside = path.join(workspace, "outside");
  await mkdir(path.dirname(scriptPath), { recursive: true });
  await copyFile(new URL("./clean.mjs", import.meta.url), scriptPath);
  for (const relativePath of ["keep.txt", ".vite/cache.js", ".vite-temp/config.mjs", "target/debug/app", ".DS_Store"]) {
    const filePath = path.join(outside, relativePath);
    await mkdir(path.dirname(filePath), { recursive: true });
    await writeFile(filePath, relativePath);
  }
  const linkType = process.platform === "win32" ? "junction" : "dir";
  await symlink(outside, path.join(projectRoot, "dist"), linkType);
  await symlink(outside, path.join(projectRoot, "node_modules"), linkType);
  await symlink(outside, path.join(projectRoot, "src-tauri"), linkType);

  const result = spawnSync(process.execPath, [scriptPath], { cwd: workspace, encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
  await assert.rejects(lstat(path.join(projectRoot, "dist")), { code: "ENOENT" });
  assert.ok((await lstat(path.join(projectRoot, "node_modules"))).isSymbolicLink());
  assert.ok((await lstat(path.join(projectRoot, "src-tauri"))).isSymbolicLink());
  for (const relativePath of ["keep.txt", ".vite/cache.js", ".vite-temp/config.mjs", "target/debug/app", ".DS_Store"]) {
    assert.equal(await readFile(path.join(outside, relativePath), "utf8"), relativePath);
  }
});
