import { lstat, rm } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const projectRoot = fileURLToPath(new URL("../", import.meta.url));
const cleanupPaths = [
  "dist",
  "target",
  "native",
  "packages",
  "iced-screens",
  "src-tauri/target",
  "test-results",
  "playwright-report",
  "node_modules/.vite",
  "node_modules/.vite-temp",
  ".DS_Store",
  "src-tauri/.DS_Store",
];

try {
  let removed = 0;
  for (const relativePath of cleanupPaths) {
    const targetPath = path.join(projectRoot, relativePath);
    try {
      // 目标最多两层，跳过符号链接父目录，避免清理项目外文件。
      if ((await lstat(path.dirname(targetPath))).isSymbolicLink()) {
        console.log(`跳过符号链接目录：${relativePath}`);
        continue;
      }
      await lstat(targetPath);
    } catch (error) {
      if (error.code === "ENOENT") continue;
      throw error;
    }
    await rm(targetPath, { recursive: true, force: true });
    removed += 1;
    console.log(`已清理：${relativePath}`);
  }
  console.log(removed ? `清理完成，共 ${removed} 项。` : "没有需要清理的临时文件。");
} catch (error) {
  console.error(`清理失败：${error.message}`);
  process.exitCode = 1;
}
