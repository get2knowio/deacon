#!/usr/bin/env node
// Test-only stand-in for the reference CLI's `devcontainer` entry point. It runs deacon with the same arguments,
// passing stdin/stdout/stderr through untouched and exiting with deacon's exit code, so the reference test suite can
// drive deacon without a single edit to a test. Used twice by scripts/parity/reference-suite/run.sh: as the `bin` of
// the shim tarball the e2e tests `npm install`, and as the repo-root `devcontainer.js` that cli.docker-arg.test.ts
// runs with `node`. The deacon binary comes from DEACON_BIN, else from deacon-bin.json written at pack time.
'use strict';
const { spawnSync } = require('child_process');
const fs = require('fs');
const path = require('path');

function deaconBin() {
	if (process.env.DEACON_BIN) {
		return process.env.DEACON_BIN;
	}
	const recorded = path.join(__dirname, 'deacon-bin.json');
	if (fs.existsSync(recorded)) {
		return JSON.parse(fs.readFileSync(recorded, 'utf8')).deaconBin;
	}
	process.stderr.write('devcontainer shim: set DEACON_BIN to the deacon binary to run\n');
	process.exit(127);
}

const result = spawnSync(deaconBin(), process.argv.slice(2), { stdio: 'inherit' });
if (result.error) {
	process.stderr.write(`devcontainer shim: ${result.error.message}\n`);
	process.exit(127);
}
if (result.signal) {
	process.kill(process.pid, result.signal);
}
process.exit(result.status === null ? 1 : result.status);
