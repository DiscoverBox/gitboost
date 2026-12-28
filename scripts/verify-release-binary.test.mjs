import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { inspectReleaseBinary } from "./verify-release-binary.mjs";

test("rejects unsupported and truncated release binaries", () => {
  assert.throws(() => inspectReleaseBinary(Buffer.alloc(0)), /header 不完整/);
  assert.throws(() => inspectReleaseBinary(Buffer.alloc(64)), /不支持/);
  const bytes = Buffer.alloc(64);
  bytes.write("MZ");
  bytes.writeUInt32LE(1024, 0x3c);
  assert.throws(() => inspectReleaseBinary(bytes), /PE header 越界/);
});

function peFixture() {
  const bytes = Buffer.alloc(1024);
  bytes.write("MZ");
  bytes.writeUInt32LE(64, 60);
  bytes.writeUInt32LE(0x4550, 64);
  bytes.writeUInt16LE(0x8664, 68);
  bytes.writeUInt16LE(1, 70);
  bytes.writeUInt16LE(240, 84);
  bytes.writeUInt16LE(0x20b, 88);
  bytes.writeUInt32LE(16, 88 + 108);
  bytes.writeUInt32LE(0x1000, 88 + 160);
  bytes.writeUInt32LE(28, 88 + 164);
  bytes.write(".rdata", 328);
  bytes.writeUInt32LE(0x1000, 328 + 12);
  bytes.writeUInt32LE(512, 328 + 16);
  bytes.writeUInt32LE(512, 328 + 20);
  bytes.writeUInt32LE(12, 512 + 12);
  return bytes;
}

test("rejects local build paths without printing the username or blocking relative source paths", () => {
  const bytes = peFixture();
  bytes.write("src/core.rs\0url-2.5.9/src/lib.rs\0/rustc/hash/library/core/src/lib.rs", 640);
  assert.equal(inspectReleaseBinary(bytes).buildPaths, false);
  for (const source of [
    "/Users/private-name/project/src/main.rs",
    "/home/private-name/project/src/main.rs",
    "C:\\Users\\private-name\\project\\src\\main.rs",
    "D:\\cache\\registry\\src\\index\\url\\src\\lib.rs",
    "/opt/cargo/git/checkouts/example/src/lib.rs",
    path.resolve(import.meta.dirname, "../src/main.rs"),
  ]) {
    for (const encoding of ["utf8", "utf16le"]) {
      const leaked = Buffer.concat([bytes, Buffer.from(source, encoding)]);
      assert.throws(() => inspectReleaseBinary(leaked),
        (error) => error.message.includes("编译路径") && !error.message.includes("private-name"));
    }
  }
});

test("accepts PE linker metadata but rejects CodeView symbols and invalid directory bounds", () => {
  const bytes = peFixture();
  for (const type of [12, 13, 16, 20]) {
    bytes.writeUInt32LE(type, 512 + 12);
    assert.deepEqual(inspectReleaseBinary(bytes).debugTypes, [type]);
  }
  bytes.writeUInt32LE(2, 512 + 12);
  assert.throws(() => inspectReleaseBinary(bytes), /CodeView PDB/);
  bytes.writeUInt32LE(0x5000, 88 + 160);
  assert.throws(() => inspectReleaseBinary(bytes), /越界/);
});

test("checks actual native Rust executables and detects disabled stripping and BLA", {
  skip: !((process.platform === "darwin" && process.arch === "arm64")
    || (process.platform === "win32" && process.arch === "x64")),
}, (t) => {
  const directory = mkdtempSync(path.join(os.tmpdir(), "gitboost-release-binary-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const source = path.join(directory, "probe.rs");
  const executable = path.join(directory, process.platform === "win32" ? "probe.exe" : "probe");
  writeFileSync(source, 'fn main() { println!("release fixture OK"); }\n');
  const compile = (strip, extra = []) => {
    const link = process.platform === "win32" && strip === "symbols"
      ? ["-C", "link-arg=/DEBUG:NONE"] : [];
    execFileSync("rustc", ["--edition=2024", "-O", "-C", `strip=${strip}`, source, "-o", executable, ...link, ...extra]);
    return readFileSync(executable);
  };
  const stripped = compile("symbols");
  assert.equal(inspectReleaseBinary(stripped).stripped, true);
  assert.throws(() => inspectReleaseBinary(Buffer.concat([stripped, Buffer.from("/Users/runner/src/main.rs")])),
    /编译路径/);
  assert.match(execFileSync(executable, { encoding: "utf8" }), /release fixture OK/);
  // Request debug info to test rejection on both native toolchains.
  assert.throws(() => inspectReleaseBinary(compile("none", ["-g"])), /未剥离|调试|debug directory/);
  const payload = path.join(directory, "payload.bin");
  writeFileSync(payload, "BLA fixture");
  let extra;
  if (process.platform === "darwin") {
    extra = ["-C", `link-arg=-Wl,-sectcreate,__TEXT,__bla,${payload}`];
  } else {
    writeFileSync(source, '#[used]\n#[unsafe(no_mangle)]\n#[unsafe(link_section = ".bla")]\nstatic GITBOOST_BLA_PAYLOAD: [u8; 3] = *b"BLA";\nfn main() {}\n');
    extra = ["-C", "link-arg=/INCLUDE:GITBOOST_BLA_PAYLOAD", "-C", "link-arg=/SECTION:.bla,R"];
  }
  assert.throws(() => inspectReleaseBinary(compile("symbols", extra)), /不应包含 BLA/);
});
