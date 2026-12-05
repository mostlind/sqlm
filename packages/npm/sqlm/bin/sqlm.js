#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const path = require("node:path");

const PLATFORMS = {
  "darwin-arm64": "@sqlm/darwin-arm64/bin/sqlm",
  "darwin-x64": "@sqlm/darwin-x64/bin/sqlm",
  "linux-x64": "@sqlm/linux-x64-gnu/bin/sqlm",
  "linux-arm64": "@sqlm/linux-arm64-gnu/bin/sqlm",
  "win32-x64": "@sqlm/win32-x64-msvc/bin/sqlm.exe",
};

function resolveBinary() {
  if (process.env.SQLM_BINARY_PATH) {
    return process.env.SQLM_BINARY_PATH;
  }
  const key = `${process.platform}-${process.arch}`;
  const pkgPath = PLATFORMS[key];
  if (!pkgPath) {
    console.error(`sqlm: unsupported platform ${key}`);
    process.exit(1);
  }
  try {
    return require.resolve(pkgPath);
  } catch {
    console.error(
      `sqlm: could not find platform binary package '${path.dirname(pkgPath)}'. ` +
        `Try reinstalling with optional dependencies enabled.`,
    );
    process.exit(1);
  }
}

const bin = resolveBinary();
const result = spawnSync(bin, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(result.error.message);
  process.exit(1);
}
process.exit(result.status ?? 1);
