#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const path = require("node:path");

const PLATFORMS = {
  "darwin-arm64": "@sqlmod/darwin-arm64/bin/sqlmod",
  "darwin-x64": "@sqlmod/darwin-x64/bin/sqlmod",
  "linux-x64": "@sqlmod/linux-x64-gnu/bin/sqlmod",
  "linux-arm64": "@sqlmod/linux-arm64-gnu/bin/sqlmod",
  "win32-x64": "@sqlmod/win32-x64-msvc/bin/sqlmod.exe",
};

function resolveBinary() {
  if (process.env.SQLMOD_BINARY_PATH) {
    return process.env.SQLMOD_BINARY_PATH;
  }
  const key = `${process.platform}-${process.arch}`;
  const pkgPath = PLATFORMS[key];
  if (!pkgPath) {
    console.error(`sqlmod: unsupported platform ${key}`);
    process.exit(1);
  }
  try {
    return require.resolve(pkgPath);
  } catch {
    console.error(
      `sqlmod: could not find platform binary package '${path.dirname(pkgPath)}'. ` +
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
