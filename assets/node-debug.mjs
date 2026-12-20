import { Session } from 'node:inspector';
import { isMainThread, Worker, workerData, parentPort } from 'node:worker_threads';
import { appendFileSync, existsSync, readFileSync } from 'node:fs';
import { SourceMap } from 'node:module';
import { isAbsolute, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';

if (isMainThread) {
    const gate = process.env.ARTSTORM_DEBUG_GATE;
    if (gate) {
        while (!existsSync(gate)) await delay(10);
    }
    if (process.env.ARTSTORM_DEBUG_ATTACH) {
        const { attach } = await import('./attach.mjs');
        try {
            const session = await attach(Number(process.env.ARTSTORM_DEBUG_ATTACH));
            await debug({ directory: process.env.ARTSTORM_DEBUG_DIRECTORY, mapped: true }, session);
        } catch (error) {
            console.error(error.message);
            process.exit(1);
        }
    } else if (process.env.ARTSTORM_DEBUG_VITEST === 'runner') {
        // Vitest rebuilds execArgv for its forks. Pass the preload through
        // NODE_OPTIONS so the Inspector runs in the process executing the file.
        process.env.ARTSTORM_DEBUG_VITEST = 'fork';
        process.env.NODE_OPTIONS = ((process.env.NODE_OPTIONS || '') + ' --import=' + import.meta.url).trim();
    } else if (process.env.ARTSTORM_DEBUG_VITEST === 'fork') {
        process.env.NODE_OPTIONS = process.env.NODE_OPTIONS.replace('--import=' + import.meta.url, '').trim();
        delete process.env.ARTSTORM_DEBUG_VITEST;
        if (process.env.VITEST && process.send) await startWorker();
    } else {
        await startWorker();
    }
} else if (workerData?.artStormDebugger) {
    const active = setInterval(() => {}, 1000);
    try {
        await debug(workerData);
    } finally {
        clearInterval(active);
    }
}

async function startWorker() {
    const worker = new Worker(new URL(import.meta.url), {
        execArgv: [],
        workerData: {
            artStormDebugger: true,
            directory: process.env.ARTSTORM_DEBUG_DIRECTORY,
            mapped: process.env.ARTSTORM_DEBUG_MAPPED === '1',
        },
    });
    await new Promise((resolve, reject) => {
        worker.once('message', (message) => message.error ? reject(new Error(message.error)) : resolve());
        worker.once('error', reject);
        worker.once('exit', (code) => reject(new Error(`Поток Inspector завершился с кодом ${code}`)));
    });
    worker.unref();
}

async function debug({ directory, mapped }, remote) {
    const session = remote ?? new Session();
    const output = join(directory, 'events.jsonl');
    const input = join(directory, 'commands.jsonl');
    const emit = (event) => appendFileSync(output, JSON.stringify(event) + '\n');
    const post = (method, params = {}) => new Promise((resolve, reject) => {
        session.post(method, params, (error, result) => error ? reject(error) : resolve(result));
    });
    const scripts = new Map();
    const installed = new Map();
    const entryHooks = new Map();
    const boundScripts = new Set();
    let breakpoints = [];
    let frames = [];
    let pause = 0;
    let paused = false;
    let offset = 0;
    let instrumentation;

    function fileUrl(value, base) {
        try {
            const url = isAbsolute(value) ? pathToFileURL(value) : new URL(value, base);
            return url.protocol === 'file:' ? url.href : null;
        } catch {
            return null;
        }
    }

    function mapFor(script) {
        if ('map' in script) return script.map;
        script.map = null;
        const { url, sourceMapURL } = script;
        if (!sourceMapURL || !fileUrl(url)) return null;
        try {
            let json;
            if (sourceMapURL.startsWith('data:')) {
                const comma = sourceMapURL.indexOf(',');
                const data = sourceMapURL.slice(comma + 1);
                json = sourceMapURL.slice(0, comma).endsWith(';base64')
                    ? Buffer.from(data, 'base64').toString() : decodeURIComponent(data);
            } else {
                const mapUrl = fileUrl(sourceMapURL, url);
                if (!mapUrl) return null;
                json = readFileSync(new URL(mapUrl), 'utf8');
            }
            const payload = JSON.parse(json);
            const mapBase = sourceMapURL.startsWith('data:') ? url : fileUrl(sourceMapURL, url);
            const sourceBase = payload.sourceRoot
                ? fileUrl(payload.sourceRoot.replace(/\/?$/, '/'), mapBase) : mapBase;
            payload.sources = payload.sources.map((source) => fileUrl(source, sourceBase) ?? source);
            script.map = { sources: payload.sources, map: new SourceMap(payload) };
        } catch {
            // A script can still be debugged at its generated location when its map is unavailable.
        }
        return script.map;
    }

    function location(script, at) {
        const source = mapFor(script)?.map.findEntry(at.lineNumber, at.columnNumber);
        const file = fileUrl(source?.originalSource ?? script.url);
        if (!file) return {};
        return {
            path: fileURLToPath(file),
            line: (source?.originalLine ?? at.lineNumber) + 1,
            column: (source?.originalColumn ?? at.columnNumber) + 1,
        };
    }

    function verified() {
        const confirmed = [...installed.values()].filter((item) => item.resolved);
        emit({ event: 'verified', points: confirmed.map(({ path, line }) => ({ path, line })) });
    }

    async function bindScript(script) {
        if (!breakpoints.length || boundScripts.has(script.scriptId)) return;
        const map = mapFor(script);
        const sources = map ? map.sources : [fileUrl(script.url)];
        const points = breakpoints.filter((bp) => sources.includes(bp.url));
        if (!points.length) return;
        boundScripts.add(script.scriptId);
        const { locations } = await post('Debugger.getPossibleBreakpoints', {
            start: { scriptId: script.scriptId, lineNumber: 0, columnNumber: 0 },
        });
        const pending = new Map(points.map((bp) => [JSON.stringify([bp.path, bp.line]), bp]));
        for (const at of locations) {
            const source = location(script, at);
            const key = JSON.stringify([source.path, source.line]);
            const bp = pending.get(key);
            if (!bp) continue;
            pending.delete(key);
            const result = await post('Debugger.setBreakpoint', { location: at });
            installed.set(result.breakpointId, { ...bp, resolved: true });
            if (!pending.size) break;
        }
    }

    async function replace(points) {
        for (const breakpointId of [...installed.keys(), ...entryHooks.keys()]) {
            await post('Debugger.removeBreakpoint', { breakpointId });
        }
        installed.clear();
        entryHooks.clear();
        boundScripts.clear();
        breakpoints = points.map((point) => ({ ...point, url: pathToFileURL(point.path).href }));
        if (mapped) {
            // Avoid interrupting the target on every new script when no
            // source breakpoints need to be bound.
            if (points.length && !instrumentation) {
                const result = await post('Debugger.setInstrumentationBreakpoint', {
                    instrumentation: 'beforeScriptExecution',
                });
                instrumentation = result.breakpointId;
            } else if (!points.length && instrumentation) {
                await post('Debugger.removeBreakpoint', { breakpointId: instrumentation });
                instrumentation = undefined;
            }
            for (const script of scripts.values()) {
                if (fileUrl(script.url)) await bindScript(script);
            }
            // tsx can compile a CommonJS entry with vm.compileFunction. V8 does not
            // always fire the instrumentation breakpoint for that wrapper.
            for (const url of new Set(breakpoints.map((bp) => bp.url))) {
                if ([...boundScripts].some((id) => fileUrl(scripts.get(id)?.url) === url)) continue;
                const { breakpointId } = await post('Debugger.setBreakpointByUrl', { url, lineNumber: 0 });
                entryHooks.set(breakpointId, url);
            }
        } else {
            for (const bp of breakpoints) {
                const result = await post('Debugger.setBreakpointByUrl', {
                    url: bp.url, lineNumber: bp.line - 1,
                });
                installed.set(result.breakpointId, { ...bp, resolved: result.locations.length > 0 });
            }
        }
        verified();
    }

    function description(property) {
        const value = property.value;
        if (!value) return property.get ? '[getter]' : '—';
        if (value.type === 'string') return JSON.stringify(value.value).slice(0, 512);
        if (value.preview?.properties.length) {
            const list = value.preview.properties.slice(0, 6)
                .map(({ name, value }) => `${name}: ${value ?? '…'}`);
            if (value.preview.overflow || value.preview.properties.length > 6) list.push('…');
            return `${value.description ?? value.type} { ${list.join(', ')} }`.slice(0, 512);
        }
        return (value.unserializableValue ?? value.description ??
            (value.value === undefined ? value.type : JSON.stringify(value.value))).slice(0, 512);
    }

    async function variables(index) {
        const frame = frames[index];
        if (!paused || !frame) return;
        const token = pause;
        const items = [];
        for (const scope of frame.scopeChain) {
            if (!['local', 'block', 'closure', 'catch', 'module', 'script'].includes(scope.type)) continue;
            const { result } = await post('Runtime.getProperties', {
                objectId: scope.object.objectId, ownProperties: true, generatePreview: true,
            });
            for (const property of result) {
                if (items.length >= 180) break;
                items.push({ name: property.name, value: description(property), scope: scope.type });
            }
        }
        if (paused && token === pause) emit({ event: 'variables', pause: token, frame: index, items });
    }

    if (!remote) session.connectToMainThread();
    session.on('Debugger.scriptParsed', ({ params }) => scripts.set(params.scriptId, params));
    session.on('Debugger.breakpointResolved', ({ params }) => {
        const item = installed.get(params.breakpointId);
        if (item) {
            item.resolved = true;
            verified();
        }
    });
    session.on('Debugger.resumed', () => {
        if (paused) emit({ event: 'resumed' });
        paused = false;
        frames = [];
    });
    session.on('Debugger.paused', ({ params }) => {
        void (async () => {
            const at = params.callFrames[0]?.location;
            const hook = params.hitBreakpoints?.some((id) => entryHooks.has(id));
            if (params.reason === 'instrumentation' || hook) {
                const script = scripts.get(at?.scriptId ?? params.data?.scriptId);
                let stopHere = false;
                if (script) {
                    try {
                        await bindScript(script);
                        const url = fileUrl(script.url);
                        for (const [id, source] of entryHooks) {
                            if (url !== source) continue;
                            await post('Debugger.removeBreakpoint', { breakpointId: id });
                            entryHooks.delete(id);
                        }
                        if (at) {
                            const source = location(script, at);
                            stopHere = breakpoints.some((bp) =>
                                bp.path === source.path && bp.line === source.line);
                        }
                        if (boundScripts.has(script.scriptId)) verified();
                    } catch (error) {
                        emit({ event: 'note', text: error.message });
                    }
                }
                if (!stopHere) {
                    await post('Debugger.resume');
                    return;
                }
            }
            paused = true;
            pause++;
            frames = params.callFrames.slice(0, 40);
            emit({ event: 'paused', pause, frames: frames.map((frame) => ({
                name: frame.functionName || '(верхний уровень)',
                ...location(scripts.get(frame.location.scriptId) ?? frame, frame.location),
            })) });
        })().catch((error) => emit({ event: 'note', text: error.message }));
    });
    await post('Runtime.enable');
    await post('Debugger.enable');

    const commands = {
        continue: 'Debugger.resume', stepOver: 'Debugger.stepOver',
        stepInto: 'Debugger.stepInto', stepOut: 'Debugger.stepOut',
    };
    let ready = false;
    for (;;) {
        try {
            const bytes = readFileSync(input);
            const end = bytes.lastIndexOf(10) + 1;
            if (end > offset) {
                const lines = bytes.subarray(offset, end).toString().trimEnd().split('\n');
                offset = end;
                for (const line of lines) {
                    const command = JSON.parse(line);
                    if (command.action === 'breakpoints') {
                        await replace(command.points);
                        if (!ready) {
                            ready = true;
                            if (remote) await post('Runtime.runIfWaitingForDebugger');
                            else parentPort.postMessage({});
                            emit({ event: 'ready' });
                        }
                    } else if (remote && command.action === 'stop') {
                        await post('Debugger.disable');
                        remote.disconnect();
                        return;
                    } else if (remote && command.action === 'pause' && !paused) {
                        await post('Debugger.pause');
                    } else if (command.action === 'variables' && command.pause === pause) {
                        await variables(command.frame);
                    } else if (paused && Object.hasOwn(commands, command.action)) {
                        await post(commands[command.action]);
                    }
                }
            }
        } catch (error) {
            if (!ready) {
                if (remote) throw error;
                parentPort.postMessage({ error: error.message });
                return;
            }
            emit({ event: 'note', text: error.message });
        }
        await delay(25);
    }
}
