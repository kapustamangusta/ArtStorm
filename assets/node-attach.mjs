import { EventEmitter, once } from 'node:events';
import { get } from 'node:http';

// Only contact the loopback port selected by the user. Do not follow redirects
// or use a different host supplied by the discovery endpoint.
async function endpoint(port) {
    if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error('Неверный порт Inspector');
    const host = '127.0.0.1';
    const request = get({ host, port, path: '/json/list', signal: AbortSignal.timeout(3500) });
    const [response] = await once(request, 'response');
    if (response.statusCode !== 200) throw new Error('На этом порту не найден Node.js Inspector');
    let data = '';
    response.setEncoding('utf8');
    for await (const chunk of response) {
        data += chunk;
        if (data.length > 256 * 1024) throw new Error('Слишком большой ответ Inspector');
    }
    const targets = JSON.parse(data);
    const node = Array.isArray(targets) && targets.find((item) => item?.type === 'node');
    if (!node?.webSocketDebuggerUrl) throw new Error('В списке Inspector нет процесса Node.js');
    const url = new URL(node.webSocketDebuggerUrl);
    if (url.protocol !== 'ws:' || url.hostname !== host || Number(url.port || 80) !== port ||
        url.username || url.password) throw new Error('Адрес Inspector не соответствует выбранному порту');
    return url;
}

// Provide the same post/on interface as node:inspector.Session so both modes
// use the same breakpoint, source map, stack and variable handling.
export async function attach(port) {
    const url = await endpoint(port);
    const socket = new WebSocket(url);
    const session = new EventEmitter();
    const pending = new Map();
    let nextId = 0;
    let mainContext;
    socket.addEventListener('error', () => {
        console.error('Ошибка соединения с Node.js Inspector');
        process.exit(1);
    });
    socket.addEventListener('close', () => process.exit(0));
    socket.addEventListener('message', ({ data }) => {
        const { id, method, params, result, error } = JSON.parse(data);
        if (id !== undefined) {
            const callback = pending.get(id);
            pending.delete(id);
            callback?.(error ? new Error(error.message) : null, result);
        } else if (method) {
            session.emit(method, { params });
        }
    });
    session.post = (method, params, callback) => {
        const id = ++nextId;
        pending.set(id, callback);
        socket.send(JSON.stringify({ id, method, params }));
    };
    session.disconnect = () => socket.close();
    // Node waits for debuggers to disconnect before it exits.
    session.on('Runtime.executionContextCreated', ({ params }) => {
        if (params.context.auxData?.isDefault) mainContext = params.context.id;
    });
    session.on('Runtime.executionContextDestroyed', ({ params }) => {
        if (params.executionContextId === mainContext) session.disconnect();
    });
    session.on('Runtime.consoleAPICalled', ({ params }) => {
        console.log(...params.args.map((arg) => arg.value ?? arg.description ?? arg.type));
    });
    await once(socket, 'open');
    // On Unix a disconnected editor can exit before the runner drops its child.
    const parent = process.ppid;
    setInterval(() => {
        if (process.ppid !== parent) process.exit(0);
    }, 1000).unref();
    return session;
}
