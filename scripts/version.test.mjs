import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";

import {
  assertReleaseTagMatches,
  compareStableVersions,
  parseStableVersion,
  parseVersion,
  setProjectVersion,
} from "./version.mjs";

test("accepts development versions and requires stable release versions", () => {
  assert.equal(parseVersion("0.3.0-dev.1").prerelease, "dev.1");
  assert.equal(parseStableVersion("1.2.3").value, "1.2.3");
  assert.throws(() => parseVersion("v1.2.3"), /无效版本/);
  assert.throws(() => parseVersion("1.2.3-01"), /无效版本/);
  assert.throws(() => parseVersion("1.2.3-dev.01"), /无效版本/);
  assert.throws(() => parseStableVersion("1.2.3-dev.1"), /不能包含预发布标识/);
  assert.ok(compareStableVersions("0.10.0", "0.9.9") > 0);
});

test("updates package metadata and validates the matching release tag", async () => {
  const projectRoot = await mkdtemp(path.join(os.tmpdir(), "gitboost-version-"));
  try {
    const entry = 'name = "gitboost"\nversion = "0.1.0"\n';
    await writeFile(path.join(projectRoot, "Cargo.toml"), "[package]\n" + entry);
    await writeFile(path.join(projectRoot, "Cargo.lock"), "[[package]]\n" + entry);

    await setProjectVersion("0.2.0", projectRoot);
    for (const filename of ["Cargo.toml", "Cargo.lock"]) {
      assert.match(await readFile(path.join(projectRoot, filename), "utf8"), /version = "0\.2\.0"/);
    }
    assert.equal(await assertReleaseTagMatches("v0.2.0", projectRoot), "0.2.0");
    await assert.rejects(
      assertReleaseTagMatches("v0.3.0", projectRoot),
      /发布版本不一致/,
    );
  } finally {
    await rm(projectRoot, { recursive: true, force: true });
  }
});
