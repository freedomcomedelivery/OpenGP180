#!/usr/bin/env node
// SPDX-License-Identifier: GPL-3.0-only
// Compare the working tree's GP-150 simulator with a trusted local commit.
// Requires Node.js, Git, tar and rustup target add wasm32-unknown-unknown.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../../', import.meta.url));
const manifest = 'crates/opengp150-wasm/Cargo.toml';
const target = 'wasm32-unknown-unknown';

function build(cwd, output, identity) {
    execFileSync('cargo', [
        'build', '--release', '--locked', '--offline', '--manifest-path', manifest,
        '--target', target, '--target-dir', output,
    ], { cwd, env: { ...process.env, ...identity }, stdio: 'inherit' });
    const wasm = readFileSync(join(output, target, 'release', 'opengp150_fw_sim.wasm'));
    return new WebAssembly.Instance(new WebAssembly.Module(wasm)).exports;
}

function api(sim) {
    return Object.keys(sim).filter(name => name.startsWith('fw_')).sort()
        .map(name => [name, typeof sim[name], sim[name].length]);
}

function pixels(sim) {
    const ptr = sim.fw_frame_ptr();
    const length = sim.fw_frame_len();
    assert.equal(length, 320 * 240 * 4, 'expected 320x240 RGBA');
    return Buffer.from(sim.memory.buffer, ptr, length);
}

function compare(before, after) {
    assert.deepEqual(api(after), api(before), 'GP-150 simulator exports changed');
    let frame = 0;
    function step(name, ...args) {
        ++frame;
        before[name](...args);
        after[name](...args);
        const screen = before.fw_get_screen_id();
        const context = `frame ${frame}, ${name}(${args.join(', ')}), reference screen ${screen}`;
        assert.equal(after.fw_get_screen_id(), screen, context);
        if (name === 'fw_jump_screen') assert.equal(screen, args[0], context);
        const expected = pixels(before);
        const actual = pixels(after);
        if (!expected.equals(actual)) {
            const pixel = Math.floor(expected.findIndex((v, i) => v !== actual[i]) / 4);
            const rgba = bytes => bytes.toString('hex', pixel * 4, pixel * 4 + 4);
            throw new Error(`${context}: pixel (${pixel % 320}, ${Math.floor(pixel / 320)})`
                + ` expected RGBA ${rgba(expected)}, got ${rgba(actual)}`);
        }
        assert.equal(after.fw_get_cpu_pct(), before.fw_get_cpu_pct(), `${context} CPU`);
        assert.equal(after.fw_get_meter_pct(), before.fw_get_meter_pct(), `${context} meter`);
    }

    step('fw_init');
    for (let screen = 0; screen < 11; ++screen) {
        step('fw_jump_screen', screen);
        for (const delta of [1, 3, -2, 1]) {
            step('fw_turn_para', delta);
            for (let knob = 0; knob < 3; ++knob) step('fw_turn_knob', knob, delta);
            step('fw_press_para');
            step('fw_turn_para', delta);
            step('fw_tick', 64);
        }
        step('fw_press_back');
        step('fw_press_global');
        step('fw_press_para');
        step('fw_turn_para', -1);
        step('fw_press_back');
        step('fw_press_back');
    }
    for (let i = 0; i < 6; ++i) {
        step('fw_press_fs', 1, 1); // Long press B to advance the footswitch mode.
        step('fw_tick', 64);
    }
    assert.equal(frame, 398);
}

function check(ref, tmp) {
    const commit = execFileSync('git', ['rev-parse', '--verify', '--end-of-options',
        `${ref}^{commit}`], { cwd: root, encoding: 'utf8' }).trim();
    const archive = join(tmp, 'source.tar');
    execFileSync('git', ['archive', '--format=tar', '--output', archive, commit,
        'BUILD_ID', 'crates/opengp150-core', 'crates/opengp150-wasm'], { cwd: root });
    execFileSync('tar', ['-xf', archive], { cwd: tmp });

    // A Git archive has no .git directory. Pin the same visible firmware identity
    // on both sides so the comparison can include every pixel of version labels.
    const metadata = JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--offline',
        '--no-deps', '--format-version', '1', '--manifest-path', manifest], { cwd: tmp }));
    const identity = {
        OPENGP150_BUILD_ID: readFileSync(join(tmp, 'BUILD_ID'), 'utf8').trim(),
        OPENGP150_GIT_HASH: commit.slice(0, 8),
        OPENGP150_RELEASE_VERSION: metadata.packages.find(p => p.name === 'opengp150-wasm').version,
    };
    const before = build(tmp, join(tmp, 'reference'), identity);
    const after = build(root, join(tmp, 'working'), identity);
    compare(before, after);
    console.log(`PASS GP-150 WASM exports and 398 RGBA frames across 11 screens match ${commit.slice(0, 8)}`);
}

if (process.argv.length > 3 || ['-h', '--help'].includes(process.argv[2])) {
    console.log('Usage: node check_gp150_wasm.mjs [trusted-local-ref]  (default 8655e3b0)');
    process.exit(process.argv.length > 3 ? 2 : 0);
}
const tmp = mkdtempSync(join(tmpdir(), 'gp150-wasm-'));
try {
    check(process.argv[2] ?? '8655e3b0', tmp);
} finally {
    rmSync(tmp, { recursive: true, force: true });
}
