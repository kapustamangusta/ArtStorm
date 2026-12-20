import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { appendFileSync, copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { attach } from '../assets/node-attach.mjs';

async function until(check, failure) {
    for (let i = 0; i < 200; i++) {
        const result = check();
        if (result) return result;
        await delay(30);
    }
    assert.fail(failure());
}

function fixture(t) {
    const dir = mkdtempSync(join(tmpdir(), 'artstorm attach '));
    const children = [];
    t.after(async () => {
        for (const child of children.reverse()) {
            if (child.exitCode !== null || child.signalCode !== null) continue;
            const exited = once(child, 'exit');
            child.kill();
            await exited;
        }
        rmSync(dir, { recursive: true, force: true });
    });
    function run(args, env = {}) {
        const child = spawn(process.execPath, args, {
            cwd: dir, windowsHide: true, env: { ...process.env, ARTSTORM_DEBUG_DIRECTORY: dir, ...env },
        });
        children.push(child);
        child.log = '';
        for (const stream of [child.stderr, child.stdout]) {
            stream.on('data', (data) => { child.log += data; });
        }
        return child;
    }
    const entry = join(dir, 'server.cjs');
    const input = join(dir, 'commands.jsonl');
    const output = join(dir, 'events.jsonl');
    const send = (command) => appendFileSync(input, JSON.stringify(command) + '\n');
    copyFileSync(new URL('../assets/node-debug.mjs', import.meta.url), join(dir, 'debug.mjs'));
    copyFileSync(new URL('../assets/node-attach.mjs', import.meta.url), join(dir, 'attach.mjs'));
    async function attach(target, lines) {
        const port = await until(() => target.log.match(/ws:\/\/127\.0\.0\.1:(\d+)/)?.[1], () => target.log);
        writeFileSync(output, '');
        writeFileSync(input, '');
        send({ action: 'breakpoints', points: lines.map((line) => ({ path: entry, line })) });
        const client = run(['--no-warnings', '--experimental-websocket', 'debug.mjs'], { ARTSTORM_DEBUG_ATTACH: port });
        let next = 0;
        const event = (name) => until(() => {
            const rows = readFileSync(output, 'utf8').split('\n').slice(0, -1).map(JSON.parse);
            const index = rows.findIndex((row, i) => i >= next && row.event === name);
            if (index < 0) return;
            next = index + 1;
            return rows[index];
        }, () => 'Waiting for ' + name + '\n' + client.log + target.log + readFileSync(output, 'utf8').slice(-2000));
        return { client, event };
    }
    return { entry, run, attach, send, output };
}

test('Vitest launcher binds breakpoints in its fork even with empty execArgv', async (t) => {
    const { entry, run, send, output } = fixture(t);
    writeFileSync(entry, [
        'const value = 42;',
        'console.log(value);',
        'if (process.env.NODE_OPTIONS.includes("debug.mjs")) process.exitCode = 1;',
    ].join('\n'));
    writeFileSync(output, '');
    send({ action: 'breakpoints', points: [{ path: entry, line: 2 }] });
    const runner = run(['--import', './debug.mjs', '-e', `
        require('node:child_process').fork('./server.cjs', [], {
            execArgv: [], env: { ...process.env, VITEST: 'true' },
        }).on('exit', code => { process.exitCode = code ?? 1; });
    `], { ARTSTORM_DEBUG_VITEST: 'runner', ARTSTORM_DEBUG_MAPPED: '1' });
    const events = () => readFileSync(output, 'utf8').split('\n').slice(0, -1).map(JSON.parse);
    const paused = await until(() => events().find(row => row.event === 'paused'), () => runner.log);
    assert.equal(paused.frames[0].path, entry);
    assert.equal(paused.frames[0].line, 2);
    assert.equal(events().filter(row => row.event === 'ready').length, 1);
    send({ action: 'continue' });
    await until(() => runner.exitCode !== null, () => runner.log);
    assert.equal(runner.exitCode, 0, runner.log);
    assert.match(runner.log, /42/);
});

test('attach to running Node, inspect, step, detach while paused and reconnect', async (t) => {
    const { entry, run, attach, send } = fixture(t);
    writeFileSync(entry, [
        'setInterval(function tick() {',
        '  const value = 42;',
        '  const next = value + 1;',
        '  console.log(next);',
        '}, 100);',
    ].join('\n'));
    const target = run(['--inspect=127.0.0.1:0', entry]);
    await until(() => target.log.includes('43'), () => target.log);
    const { client, event } = await attach(target, [3]);
    await event('ready');
    const paused = await event('paused');
    assert.equal(paused.frames[0].path, entry);
    assert.equal(paused.frames[0].line, 3);
    send({ action: 'variables', frame: 0, pause: paused.pause });
    assert.ok((await event('variables')).items.some((item) => item.name === 'value' && item.value === '42'));
    send({ action: 'stepOver' });
    assert.equal((await event('paused')).frames[0].line, 4);
    const before = target.log.length;
    send({ action: 'stop' });
    await until(() => client.exitCode === 0, () => client.log);
    await until(() => target.log.slice(before).includes('43'), () => target.log);
    const again = await attach(target, []);
    await again.event('ready');
    send({ action: 'pause' });
    await again.event('paused');
    send({ action: 'continue' });
    await again.event('resumed');
    send({ action: 'breakpoints', points: [{ path: entry, line: 4 }] });
    assert.equal((await again.event('paused')).frames[0].line, 4);
    send({ action: 'breakpoints', points: [] });
    send({ action: 'continue' });
    await again.event('resumed');
    assert.equal(target.exitCode, null);
});

test('release --inspect-brk and disconnect when the target finishes', async (t) => {
    const { entry, run, attach, send } = fixture(t);
    writeFileSync(entry, 'console.log("done");\n');
    const target = run(['--inspect-brk=127.0.0.1:0', entry]);
    const { client, event } = await attach(target, []);
    await event('paused');
    send({ action: 'continue' });
    await until(() => target.exitCode === 0 && client.exitCode === 0, () => target.log + client.log);
    assert.match(target.log, /done/);
});

test('reject a non-Node target or a WebSocket on a different port', async (t) => {
    let response = [];
    const server = createServer((request, res) => {
        assert.equal(request.url, '/json/list');
        res.end(JSON.stringify(response));
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    t.after(() => server.close());
    const { port } = server.address();
    response = [{ type: 'page', webSocketDebuggerUrl: 'ws://127.0.0.1:' + port + '/test' }];
    await assert.rejects(attach(port), /нет процесса Node.js/);
    response = [{ type: 'node', webSocketDebuggerUrl: 'ws://127.0.0.1:1/test' }];
    await assert.rejects(attach(port), /не соответствует/);
});
