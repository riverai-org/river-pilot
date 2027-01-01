import { createServer } from 'node:http';
import { randomUUID } from 'node:crypto';
import { setInterval, clearInterval } from 'node:timers';
import { URL, URLSearchParams } from 'node:url';

const port = Number(process.argv[2] ?? process.env.FAKE_RESPONSES_PORT ?? 0);

function userText(item) {
  return item.content
    .filter((part) => part.type === 'input_text')
    .map((part) => part.text)
    .join('\n');
}

const LATE_RESULT = /^Result of `[^`]+` call (\S+) [^\n]*:\n/;

function isUserPrompt(item) {
  return item.type === 'message' && item.role === 'user' && !LATE_RESULT.test(userText(item));
}

function promptText(item) {
  return userText(item).replace(/^Human request [^\n]+\n\n/, '');
}

function lastUserText(input) {
  const item = input.findLast(isUserPrompt);
  return item ? promptText(item) : '';
}

function durableCopy(input, heading) {
  for (let index = input.length - 1; index >= 0; index--) {
    const item = input[index];
    if (item.type !== 'message' || item.role !== 'developer') continue;
    const text = item.content?.[0]?.text ?? '';
    if (text.startsWith(heading)) return text.slice(text.indexOf('\n\n') + 2).trim();
  }
  return null;
}

function outputsSinceLastUser(input) {
  const boundary = input.findLastIndex(isUserPrompt);
  const late = new Map();
  input.forEach((item, index) => {
    const match = item.type === 'message' && userText(item).match(LATE_RESULT);
    if (match) late.set(match[1], { index, output: userText(item).slice(match[0].length) });
  });
  const outputs = [];
  input.forEach((item, index) => {
    if (item.type !== 'function_call_output') return;
    const result = late.get(item.call_id);
    if (result) {
      if (result.index > boundary) outputs.push(result.output);
    } else if (index > boundary || item.output.includes('still running')) {
      outputs.push(item.output);
    }
  });
  return outputs;
}

function sse(res, events) {
  for (const event of events) res.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
}

function textEvents(text, phase) {
  const id = `msg_${randomUUID()}`;
  const message = { type: 'message', id, role: 'assistant', ...(phase ? { phase } : {}) };
  const reasoning = `rs_${randomUUID()}`;
  const events = [
    { type: 'response.created', response: { id: `resp_${randomUUID()}` } },
    {
      type: 'response.output_item.added',
      output_index: 0,
      item: { type: 'reasoning', id: reasoning, summary: [] },
    },
    ...['Checking what ', 'the user asked for.'].map((delta) => ({
      type: 'response.reasoning_summary_text.delta',
      item_id: reasoning,
      output_index: 0,
      summary_index: 0,
      delta,
    })),
    {
      type: 'response.output_item.done',
      output_index: 0,
      item: {
        type: 'reasoning',
        id: reasoning,
        summary: [{ type: 'summary_text', text: 'Checking what the user asked for.' }],
      },
    },
    {
      type: 'response.output_item.added',
      output_index: 0,
      item: { ...message, content: [] },
    },
  ];
  for (const chunk of text.match(/[\s\S]{1,24}/g) ?? [])
    events.push({ type: 'response.output_text.delta', item_id: id, delta: chunk });
  events.push({
    type: 'response.output_item.done',
    output_index: 0,
    item: { ...message, content: [{ type: 'output_text', text }] },
  });
  return events;
}

function callEvents(name, args) {
  const callId = `call_${randomUUID()}`;
  const reasoning = `rs_${randomUUID()}`;
  return [
    { type: 'response.created', response: { id: `resp_${randomUUID()}` } },
    {
      type: 'response.output_item.added',
      output_index: 0,
      item: { type: 'reasoning', id: reasoning, summary: [] },
    },
    {
      type: 'response.output_item.done',
      output_index: 0,
      item: { type: 'reasoning', id: reasoning, summary: [], encrypted_content: 'opaque' },
    },
    {
      type: 'response.output_item.done',
      output_index: 0,
      item: {
        type: 'function_call',
        id: `fc_${randomUUID()}`,
        call_id: callId,
        name,
        arguments: JSON.stringify(args),
      },
    },
  ];
}

function completed() {
  return {
    type: 'response.completed',
    response: {
      id: `resp_${randomUUID()}`,
      usage: {
        input_tokens: 1200,
        input_tokens_details: { cached_tokens: 200 },
        output_tokens: 80,
        output_tokens_details: { reasoning_tokens: 10 },
        total_tokens: 1280,
      },
    },
  };
}

const result = (note) =>
  `# Result\n\nAgent completed this thread. ${note}\n\n- Inspected the code\n- Verified the result`;

const retryAttempts = new Map();
const burstRequests = new Map();

async function emptyReasoningBurst(res, scenario, input) {
  const requests = burstRequests.get(scenario) ?? [];
  requests.push(input.filter(isUserPrompt).map(promptText));
  burstRequests.set(scenario, requests);
  if (requests.length === 1) {
    sse(res, [{ type: 'response.created', response: { id: `resp_${randomUUID()}` } }]);
    for (let index = 0; index < 256; index++) {
      const item = { type: 'reasoning', id: `rs_${randomUUID()}`, summary: [] };
      sse(res, [{ type: 'response.output_item.added', output_index: index, item }]);
      // Hold the 256th item open until the follow-up has joined this turn.
      if (index === 255 && !(await waitForGate(`burst-${scenario}`, res))) return;
      sse(res, [
        {
          type: 'response.output_item.done',
          output_index: index,
          item: { ...item, encrypted_content: 'opaque' },
        },
      ]);
    }
    // No terminal event or EOF: the client must close this stream itself.
    await waitForGate(`burst-${scenario}-disconnect`, res);
    return;
  }
  const events = textEvents('Recovered after empty reasoning.', 'final_answer');
  sse(res, events.slice(0, 1));
  if (scenario === 'stop' && !(await waitForGate('burst-stop-replacement', res))) return;
  sse(res, [...events.slice(1), completed()]);
  res.end();
}

// Requests the app sent to the stand-in for Serper, for tests/web-search.e2e.mjs.
const serperRequests = [];
// Tab suggestion requests, for tests/next-message.e2e.mjs, and the one
// suggestion every such request gets: long enough to wrap in a narrow window.
const nextMessageRequests = [];
const NEXT_MESSAGE =
  'Add a CRLF regression test for parseLines that covers a trailing newline and an empty final line, then run the parser suite.';
const gates = new Map();

async function waitForGate(name, res, timeout = 30_000) {
  if (res.destroyed) return false;
  if (gates.has(name)) throw new Error(`Fixture gate ${name} already has a waiter`);
  return new Promise((resolve) => {
    const finish = (released) => {
      clearTimeout(deadline);
      res.off('close', canceled);
      gates.delete(name);
      resolve(released);
    };
    const canceled = () => finish(false);
    const deadline = setTimeout(() => {
      process.stderr.write(`Fixture gate ${name} timed out waiting for release or cancellation\n`);
      res.destroy();
      finish(false);
    }, timeout);
    gates.set(name, () => finish(true));
    res.once('close', canceled);
  });
}

let outage = null;
// `/test/unavailable`: model turns answer `status` until `until`, as a
// service that is down behind its gateway does; `log` keeps each turn
// request's status and `x-river-pilot-retry` header from then on.
const unavailable = { until: 0, status: 503, log: [] };

function startOutage(seconds) {
  if (outage) return outage;
  const address = server.address();
  outage = new Promise((resolve) => {
    server.close(() => {
      setTimeout(() => {
        server.listen(address.port, address.address, () => {
          outage = null;
          resolve();
        });
      }, seconds * 1000);
    });
    server.closeAllConnections();
  });
  return outage;
}

/**
 * A stand-in OAuth server under `/oauth` that offers token exchange (RFC
 * 8693), for linked sign-in: the scenario seeds the hub with
 * `seed-access`/`seed-refresh`; every token it issues is accepted until
 * revoked. `/test/oauth` reports what it was asked.
 */
const oauth = {
  access: new Set(['seed-access']),
  refresh: new Set(['seed-refresh']),
  issued: 0,
  exchanges: [],
  revoked: [],
};

function oauthTokens() {
  oauth.issued += 1;
  const access = `issued-access-${oauth.issued}`;
  const refresh = `issued-refresh-${oauth.issued}`;
  oauth.access.add(access);
  oauth.refresh.add(refresh);
  return { access_token: access, token_type: 'Bearer', refresh_token: refresh, expires_in: 900 };
}

function answerOauth(req, res, body) {
  const url = new URL(req.url, 'http://localhost');
  const json = (status, value) => {
    res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' });
    res.end(JSON.stringify(value));
  };
  if (req.method === 'GET' && url.pathname === '/.well-known/oauth-authorization-server/oauth') {
    const base = `http://${req.headers.host}/oauth`;
    return json(200, {
      issuer: base,
      authorization_endpoint: `${base}/authorize`,
      token_endpoint: `${base}/token`,
      revocation_endpoint: `${base}/revoke`,
      response_types_supported: ['code'],
      code_challenge_methods_supported: ['S256'],
      grant_types_supported: [
        'authorization_code',
        'refresh_token',
        'urn:ietf:params:oauth:grant-type:token-exchange',
      ],
    });
  }
  const form = Object.fromEntries(new URLSearchParams(body));
  if (req.method === 'POST' && url.pathname === '/oauth/token') {
    if (form.grant_type === 'urn:ietf:params:oauth:grant-type:token-exchange') {
      oauth.exchanges.push({ subject: form.subject_token, device: form.device_name ?? null });
      if (!oauth.access.has(form.subject_token)) return json(400, { error: 'invalid_grant' });
      return json(200, {
        ...oauthTokens(),
        issued_token_type: 'urn:ietf:params:oauth:token-type:access_token',
      });
    }
    if (form.grant_type === 'refresh_token') {
      if (!oauth.refresh.has(form.refresh_token)) return json(400, { error: 'invalid_grant' });
      return json(200, oauthTokens());
    }
    return json(400, { error: 'unsupported_grant_type' });
  }
  if (req.method === 'POST' && url.pathname === '/oauth/revoke') {
    oauth.refresh.delete(form.token);
    oauth.revoked.push(form.token);
    res.writeHead(200);
    res.end();
    return;
  }
  if (req.method === 'GET' && url.pathname === '/test/oauth') {
    return json(200, { exchanges: oauth.exchanges, revoked: oauth.revoked });
  }
  return false;
}

const server = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => (body += chunk));
  req.on('end', async () => {
    if (
      req.url.startsWith('/oauth/') ||
      req.url.startsWith('/.well-known/oauth-authorization-server/oauth') ||
      req.url === '/test/oauth'
    ) {
      if (answerOauth(req, res, body) !== false) return;
    }
    if (req.method === 'POST' && req.url.startsWith('/test/outage?')) {
      const seconds = Number(new URL(req.url, 'http://localhost').searchParams.get('seconds'));
      res.writeHead(204);
      res.end();
      setTimeout(() => startOutage(seconds), 0);
      return;
    }
    if (req.url.startsWith('/test/unavailable')) {
      const params = new URL(req.url, 'http://localhost').searchParams;
      if (req.method === 'POST') {
        unavailable.until = Date.now() + Number(params.get('seconds')) * 1000;
        unavailable.status = Number(params.get('status') ?? 503);
        res.writeHead(204);
        res.end();
      } else {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify(unavailable.log));
      }
      return;
    }
    if (req.method === 'POST' && req.url === '/v1/responses' && unavailable.until) {
      const down = Date.now() < unavailable.until;
      unavailable.log.push({
        at: Date.now(),
        status: down ? unavailable.status : 200,
        retry: req.headers['x-river-pilot-retry'] ?? null,
      });
      if (down) {
        res.writeHead(unavailable.status, { 'content-type': 'text/plain' });
        res.end('upstream connect error or disconnect/reset before headers');
        return;
      }
    }
    if (req.method === 'GET' && req.url.startsWith('/test/burst/')) {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(burstRequests.get(req.url.slice('/test/burst/'.length)) ?? []));
      return;
    }
    if (req.method === 'GET' && req.url === '/test/next-message') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(nextMessageRequests));
      return;
    }
    if (req.method === 'GET' && req.url === '/test/serper') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(serperRequests));
      return;
    }
    if (req.method === 'POST' && req.url.startsWith('/serper/')) {
      serperRequests.push({
        path: req.url.slice('/serper'.length),
        key: req.headers['x-api-key'] ?? null,
        body: JSON.parse(body || 'null'),
      });
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          organic: [1, 2, 3, 4].map((n) => ({
            title: `Fixture result ${n}`,
            link: `https://example.invalid/result-${n}`,
            snippet: `Fixture snippet ${n}`,
            position: n,
          })),
          answerBox: { answer: 'Fixture answer', link: 'https://example.invalid/answer' },
        }),
      );
      return;
    }
    if (req.url.startsWith('/test/gates/')) {
      const name = decodeURIComponent(req.url.slice('/test/gates/'.length));
      if (req.method === 'GET') {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ waiting: gates.has(name) }));
      } else if (req.method === 'POST') {
        const release = gates.get(name);
        if (typeof release === 'function') {
          res.writeHead(204);
          release();
        } else {
          res.writeHead(409);
        }
        res.end();
      } else if (req.method === 'PUT') {
        if (await waitForGate(name, res)) res.end('released');
      } else {
        res.writeHead(405);
        res.end();
      }
      return;
    }
    if (
      req.method === 'GET' &&
      new URL(req.url, 'http://localhost').pathname === '/v1beta/models'
    ) {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          models: [
            {
              name: 'models/gemini-4-argon',
              displayName: 'Gemini 4 Argon',
              supportedGenerationMethods: ['generateContent'],
            },
          ],
        }),
      );
      return;
    }
    if (req.method === 'GET' && req.url === '/v1/models') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          data: [
            { id: 'gpt-5.5', owned_by: 'openai' },
            { id: 'gpt-6-astra', owned_by: 'openai' },
            { id: 'gpt-6.2-astra', owned_by: 'openai' },
            { id: 'gpt-5.5-mini', owned_by: 'openai' },
            { id: 'gpt-5.5-2026-03-01', owned_by: 'openai' },
            { id: 'whisper-1', owned_by: 'openai' },
            { id: 'claude-fable-5-1', owned_by: 'anthropic' },
            { id: 'zai-org/GLM-5.3-Flash', owned_by: 'open-weights' },
          ],
        }),
      );
      return;
    }
    if (req.url === '/v1/responses/compact') {
      const input = JSON.parse(body).input ?? [];
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          output: [
            {
              type: 'message',
              role: 'user',
              content: [{ type: 'input_text', text: `[summary of ${input.length} items]` }],
            },
          ],
        }),
      );
      return;
    }
    if (req.url !== '/v1/responses') {
      res.writeHead(404);
      res.end('not found');
      return;
    }
    const request = JSON.parse(body);
    const input = request.input ?? [];
    // GPT-6.2 and later carry the system prompt as the leading developer message.
    const system =
      request.instructions ?? (input[0]?.role === 'developer' ? userText(input[0]) : '');
    if (String(system).startsWith("Suggest the user's next message")) {
      nextMessageRequests.push(request);
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      sse(res, [...textEvents(JSON.stringify(NEXT_MESSAGE)), completed()]);
      res.end();
      return;
    }
    if (String(system).startsWith('Name this coding thread')) {
      // "gated title fixture NAME" holds the title until gate title-NAME is released.
      const gate = lastUserText(input).match(/gated title fixture (\S+)/)?.[1];
      if (gate && !(await waitForGate(`title-${gate}`, res))) return;
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      sse(res, [...textEvents('"Scheduler retry policy."'), completed()]);
      res.end();
      return;
    }
    const prompt = lastUserText(input);
    const outputs = outputsSinceLastUser(input);
    if (prompt.includes('hello-river-pilot.txt')) {
      const events = outputs.length
        ? textEvents('Created hello-river-pilot.txt with the onboarding success line.')
        : callEvents('write_file', {
            path: 'hello-river-pilot.txt',
            content: 'River Pilot onboarding works.\n',
          });
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'retry exhaustion fixture' || prompt === 'retry cancellation fixture') {
      const key = JSON.stringify(input);
      const attempt = (retryAttempts.get(key) ?? 0) + 1;
      retryAttempts.set(key, attempt);
      if (prompt === 'retry cancellation fixture' && attempt > 1) {
        res.writeHead(200, { 'content-type': 'text/event-stream' });
        const events = textEvents('Recovered unless canceled.');
        sse(res, events.slice(0, 2));
        if (!(await waitForGate('retry-cancellation', res))) return;
        sse(res, [...events.slice(2), completed()]);
        res.end();
      } else {
        // Exhaustion needs an answer that keeps the fixed four tries: a 502
        // may have reached the model. A plain 503 is waited out as an
        // outage instead (service-outage.e2e.mjs).
        const status = prompt === 'retry exhaustion fixture' ? 502 : 503;
        res.writeHead(status, { 'content-type': 'application/json', 'retry-after': '1' });
        res.end(JSON.stringify({ error: { message: 'Fixture provider unavailable' } }));
      }
      return;
    }
    if (prompt === 'retry permanent failure fixture') {
      res.writeHead(401, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: { message: 'Fixture invalid credential' } }));
      return;
    }
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    if (JSON.stringify(input).includes('restart mid-tool fixture')) {
      // Once its grace for results ends, the session asks the model again
      // with the call still running, its output a placeholder: that is no
      // result, and the model waits for one.
      const ended = outputs.filter((output) => !output.startsWith('Tool call is still running.'));
      const events =
        prompt !== 'restart mid-tool fixture'
          ? textEvents('Resumed after the restart.')
          : ended.length
            ? textEvents('The tool ended before the restart.')
            : outputs.length
              ? textEvents('Waiting for the tool to finish.')
              : callEvents('bash', {
                  command: 'printf started > restart-mid-tool-started && sleep 300',
                  description: 'Run until the daemon restarts',
                });
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'history fixture') {
      // A long transcript: 150 tool calls with 12 KB of output each.
      if (outputs.length < 150) {
        sse(res, [
          ...callEvents('bash', { command: "head -c 12000 /dev/zero | tr '\\0' h" }),
          completed(),
        ]);
      } else {
        sse(res, [...textEvents('history fixture done'), completed()]);
      }
      res.end();
      return;
    }
    if (prompt === 'pending scratchpad fixture' && !outputs.length) {
      const events = callEvents('scratchpad', { revision: 0, text: 'Pending work verified.' });
      const call = events.at(-1);
      sse(res, [
        ...events.slice(0, -1),
        { ...call, type: 'response.output_item.added', item: { ...call.item, arguments: '' } },
        {
          type: 'response.function_call_arguments.delta',
          item_id: call.item.id,
          delta: '{"revision":0,"text":"Pending',
        },
      ]);
      if (!(await waitForGate('pending-scratchpad', res))) return;
      sse(res, [call, completed()]);
      res.end();
      return;
    }
    if (prompt === 'pending scratchpad fixture' || prompt === 'pending scratchpad followup') {
      if (!(await waitForGate('pending-scratchpad-result', res))) return;
      sse(res, [...textEvents('Scratchpad saved.', 'final_answer'), completed()]);
      res.end();
      return;
    }
    // "window stream fixture NAME" shows its first words, then the rest once
    // gate window-NAME is released.
    const streaming = prompt.match(/window stream fixture (\S+)/)?.[1];
    if (streaming) {
      const events = textEvents(`Streaming to ${streaming}, then finished ${streaming}.`);
      const delta = events.find((event) => event.type === 'response.output_text.delta');
      const rest = events.filter((event) => event.type !== delta.type);
      sse(res, [...rest.slice(0, -1), { ...delta, delta: `Streaming to ${streaming}` }]);
      if (!(await waitForGate(`window-${streaming}`, res))) return;
      const end = { ...delta, delta: `, then finished ${streaming}.` };
      sse(res, [end, rest.at(-1), completed()]);
      res.end();
      return;
    }
    if (prompt === 'trace activity fixture') {
      if (!(await waitForGate('trace-activity', res))) return;
      sse(res, [...textEvents('Activity fixture complete.'), completed()]);
      res.end();
      return;
    }
    if (prompt === 'on-demand compaction history fixture') {
      const history = Array.from({ length: 600 }, (_, i) => `Saved compaction entry ${i}.`).join(
        '\n',
      );
      sse(res, [...textEvents(history), completed()]);
      res.end();
      return;
    }
    if (prompt.trim().startsWith('/chief-of-staff')) {
      const events = outputs.length
        ? textEvents('Chief of staff loaded.')
        : callEvents('skill_use', { name: 'chief-of-staff' });
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt.trim().startsWith('/compact')) {
      const answered = (name) =>
        input.some(
          (item) =>
            item.type === 'function_call' &&
            item.name === name &&
            input.some(
              (output) => output.type === 'function_call_output' && output.call_id === item.call_id,
            ),
        );
      const events = !answered('skill_use')
        ? callEvents('skill_use', { name: 'compact' })
        : !answered('compact')
          ? callEvents('compact', {})
          : textEvents('Compaction request handled.');
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'terminal-only loop fixture') {
      const requests = burstRequests.get('terminal') ?? [];
      requests.push(input.filter(isUserPrompt).map(promptText));
      burstRequests.set('terminal', requests);
      if (requests.length > 1) {
        sse(res, [...textEvents('Unexpected continuation.'), completed()]);
      } else {
        const answer = textEvents('A repeated status paragraph. '.repeat(90)).at(-1).item;
        const tool = callEvents('read_file', { path: 'README.md' }).at(-1).item;
        sse(res, [
          {
            type: 'response.incomplete',
            response: {
              id: `resp_${randomUUID()}`,
              incomplete_details: { reason: 'max_output_tokens' },
              output: [answer, tool],
            },
          },
        ]);
      }
      res.end();
      return;
    }
    if (prompt === 'repeating response fixture') {
      const events = textEvents('A repeated status paragraph. '.repeat(90), 'final_answer');
      sse(res, events.slice(0, -1));
      await waitForGate('repeating-disconnect', res);
      return;
    }
    const burst = prompt.match(/^empty reasoning fixture (recover|stop)\b/);
    if (burst) return emptyReasoningBurst(res, burst[1], input);
    if (prompt === 'retry interrupted stream fixture') {
      if (outputs.length) {
        sse(res, [...textEvents('Recovered after the interrupted stream.'), completed()]);
        res.end();
        return;
      }
      const key = JSON.stringify(input);
      const attempt = (retryAttempts.get(key) ?? 0) + 1;
      retryAttempts.set(key, attempt);
      if (attempt === 1) {
        sse(res, [
          ...textEvents('Discard this interrupted draft.'),
          ...callEvents('bash', {
            command: 'printf x >> retry-side-effect',
            description: 'Record recovered tool execution',
          }),
        ]);
        await new Promise((resolve) => setTimeout(resolve, 100));
        res.destroy();
      } else {
        const events = callEvents('bash', {
          command: 'printf x >> retry-side-effect',
          description: 'Record recovered tool execution',
        });
        sse(res, events.slice(0, 2));
        if (!(await waitForGate('retry-reconnected', res))) return;
        sse(res, [...events.slice(2), completed()]);
        res.end();
      }
      return;
    }
    if (prompt.startsWith('peer image fixture ')) {
      sse(res, [
        ...textEvents(`![kind mode](${prompt.slice('peer image fixture '.length)})`),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt === 'hosted search fixture') {
      const search = `ws_${randomUUID()}`;
      const answer = 'Rust 1.99.1 is the latest stable release.';
      const events = textEvents(answer);
      const done = events.at(-1);
      done.item.content[0].annotations = [
        {
          type: 'url_citation',
          start_index: 0,
          end_index: answer.length,
          url: 'https://blog.rust-lang.org/2026/10/15/Rust-1.99.1/',
          title: 'Announcing Rust 1.99.1',
        },
      ];
      sse(res, [
        {
          type: 'response.output_item.added',
          output_index: 0,
          item: { type: 'web_search_call', id: search, status: 'in_progress' },
        },
        {
          type: 'response.output_item.done',
          output_index: 0,
          item: {
            type: 'web_search_call',
            id: search,
            status: 'completed',
            action: {
              type: 'search',
              query: 'latest stable rust release',
              sources: [{ type: 'url', url: 'https://blog.rust-lang.org/releases/' }],
            },
          },
        },
        ...events,
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt === 'mermaid fixture') {
      sse(res, [
        ...textEvents('```mermaid\nflowchart TD\n  A[Start] --> B[Finish]\n```'),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt === 'completion attention fixture') {
      const hasFinal = input.some(
        (item) =>
          item.type === 'message' && item.role === 'assistant' && item.phase === 'final_answer',
      );
      if (!outputs.length) {
        sse(res, [
          ...callEvents('bash', {
            command: `curl --silent --show-error --fail --max-time 30 --request PUT http://127.0.0.1:${server.address().port}/test/gates/reply-attention-pending-tool`,
            description: 'Hold cleanup until the completed reply is checked',
          }),
          completed(),
        ]);
      } else if (!hasFinal) {
        if (!(await waitForGate('reply-attention-pending-final', res))) return;
        sse(res, textEvents('The requested result is ready.', 'final_answer'));
        if (!(await waitForGate('reply-attention-pending-completion', res))) return;
        sse(res, [completed()]);
      } else {
        if (!(await waitForGate('reply-attention-pending-late', res))) return;
        sse(res, [completed()]);
      }
      res.end();
      return;
    }
    if (prompt === 'reply attention fixture' || prompt === 'reply attention later final fixture') {
      const finalText = 'The requested result is ready while cleanup continues.';
      const hasProgressTool = input.some(
        (item) => item.type === 'function_call' && item.name === 'read_thread',
      );
      const hasFinal = input.some(
        (item) =>
          item.type === 'message' && item.role === 'assistant' && item.phase === 'final_answer',
      );
      const hasNotification = input.some(
        (item) => item.type === 'function_call' && item.name === 'notify_user',
      );
      if (!outputs.length) {
        sse(res, [
          ...callEvents('bash', {
            command: `curl --silent --show-error --fail --max-time 30 --request PUT http://127.0.0.1:${server.address().port}/test/gates/reply-attention-tool`,
            description: 'Hold cleanup until the notification is read',
          }),
          completed(),
        ]);
      } else if (!hasProgressTool) {
        if (!(await waitForGate('reply-attention-progress', res))) return;
        sse(res, [
          ...textEvents('Checking the result before answering.', 'commentary'),
          ...callEvents('read_thread', {}),
          completed(),
        ]);
      } else if (!hasFinal) {
        if (!(await waitForGate('reply-attention-final', res))) return;
        sse(res, textEvents(finalText, 'final_answer'));
        if (!(await waitForGate('reply-attention-completion', res))) return;
        sse(res, [...callEvents('read_thread', {}), completed()]);
      } else if (!hasNotification) {
        if (!(await waitForGate('reply-attention-notify', res))) return;
        sse(res, [
          ...callEvents('notify_user', { message: 'The result needs your review.' }),
          completed(),
        ]);
      } else {
        const gate = gates.has('reply-attention-tool')
          ? 'reply-attention-notified'
          : 'reply-attention-late';
        if (!(await waitForGate(gate, res))) return;
        sse(res, [
          ...(gate === 'reply-attention-late' && prompt === 'reply attention later final fixture'
            ? textEvents('Cleanup finished with a new result.', 'final_answer')
            : []),
          completed(),
        ]);
      }
      res.end();
      return;
    }
    if (prompt === 'notification only fixture' || prompt === 'notification and final fixture') {
      if (!outputs.length) {
        if (!(await waitForGate('reply-attention-only-notify', res))) return;
        sse(res, [
          ...callEvents('notify_user', { message: 'The requested work is complete.' }),
          ...(prompt === 'notification and final fixture'
            ? textEvents('The same response also contains a final reply.', 'final_answer')
            : []),
          completed(),
        ]);
      } else {
        if (!(await waitForGate('reply-attention-only-completion', res))) return;
        sse(res, [completed()]);
      }
      res.end();
      return;
    }
    if (prompt === 'thread instructions fixture') {
      const instructions = '検証結果を毎回報告する。';
      const events =
        outputs.length === 0
          ? callEvents('read_thread', {})
          : outputs.length === 1
            ? callEvents('set_thread_instructions', {
                previous: JSON.parse(outputs[0]).thread.instructions,
                instructions,
              })
            : textEvents(
                JSON.stringify({
                  instructionsInContext:
                    durableCopy(request.input, '# Thread instructions (current;') === instructions,
                  inSystem: String(system).includes(instructions),
                }),
              );
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'scratchpad fixture') {
      const text = '## Open loops\n\n- PR #12: CI running\n- 待ち: レビュー結果';
      const events =
        outputs.length === 0
          ? callEvents('read_thread', {})
          : outputs.length === 1
            ? callEvents('scratchpad', {
                text,
                revision: JSON.parse(outputs[0]).thread.scratchpadRevision,
              })
            : textEvents(
                JSON.stringify({
                  scratchpadInContext:
                    durableCopy(request.input, '# Scratchpad (current;') === text,
                  headed: request.input.some(
                    (item) =>
                      item.role === 'developer' &&
                      item.content?.[0]?.text?.includes(
                        'replaces every earlier scratchpad copy above) — yours;',
                      ),
                  ),
                  inSystem: String(system).includes(text),
                }),
              );
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'web search fixture') {
      const events = outputs.length
        ? textEvents('Searched the web.')
        : callEvents('web_search', { query: 'river-pilot fixture query', num: 3 });
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'chatgpt agent setup fixture') {
      const actions = ['status', 'sign_in', 'wait', 'cancel', 'sign_out'];
      const events =
        outputs.length < actions.length
          ? callEvents('chatgpt', { action: actions[outputs.length] })
          : textEvents('Account setup tools checked without opening a browser.');
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'scheduled sleep fixture') {
      const events =
        outputs.length === 0
          ? callEvents('skill_use', { name: 'thread-sleep' })
          : outputs.length === 1
            ? callEvents('sleep_thread', {
                until: new Date(Date.now() + 3600000).toISOString(),
                reminder: 'Review this thread',
              })
            : textEvents('Sleep is scheduled. The reminder will not run the agent.');
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt.includes('sleep resume fixture')) {
      const step = prompt.includes('Reminder:')
        ? textEvents('Woke on the reminder; done.')
        : outputs.length === 0
          ? callEvents('sleep_thread', {
              until: new Date(Date.now() + 4000).toISOString(),
              reminder: 'sleep resume fixture reminder',
            })
          : textEvents('Sleeping until the reminder.');
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (['empty completion fixture', 'empty completion failure fixture'].includes(prompt)) {
      if (!outputs.length) {
        sse(res, [...callEvents('bash', { command: 'printf finished' }), completed()]);
      } else if (prompt === 'empty completion fixture' && input.at(-1)?.role === 'developer') {
        sse(res, [...textEvents('The current request is complete.'), completed()]);
      } else {
        sse(res, [completed()]);
      }
      res.end();
      return;
    }
    if (prompt.includes('work log report fixture')) {
      sse(
        res,
        outputs.length
          ? [...textEvents('```json\n' + outputs.at(-1) + '\n```'), completed()]
          : [
              ...callEvents('read_activity', {
                from: '2000-01-01T00:00:00Z',
                to: '2100-01-01T00:00:00Z',
              }),
              completed(),
            ],
      );
      res.end();
      return;
    }
    if (prompt.includes('peer skill fixture')) {
      sse(res, [
        ...(outputs.length
          ? textEvents('Peer skill loaded.')
          : callEvents('skill_use', { name: 'peer-release' })),
        completed(),
      ]);
      res.end();
      return;
    }
    const badWifi = prompt.match(/bad wifi fixture (\S+)/);
    if (badWifi) {
      const filler = Array.from({ length: 40 }, (_, line) => `Line ${line} of the reply.`);
      sse(res, [
        ...(outputs.length
          ? textEvents(`Reply to ${badWifi[1]}.\n\n${filler.join('\n')}`)
          : callEvents('skill_use', { name: 'peer-release' })),
        completed(),
      ]);
      res.end();
      return;
    }
    const badWifiBig = prompt.match(/bad wifi big fixture (\S+)/);
    if (badWifiBig) {
      const filler = Array.from({ length: 2_000 }, (_, line) => `Line ${line} of a long reply.`);
      sse(res, [...textEvents(`Reply to ${badWifiBig[1]}.\n\n${filler.join('\n')}`), completed()]);
      res.end();
      return;
    }
    const badWifiOwner = prompt.match(/bad wifi owner fixture (\S+)/);
    if (badWifiOwner) {
      const [, tag] = badWifiOwner;
      if (!outputs.length) {
        const keepalive = setInterval(() => res.write(': waiting\n\n'), 10_000);
        const released = await waitForGate(`bad-wifi-owner-${tag}`, res, 600_000);
        clearInterval(keepalive);
        if (!released) return;
      }
      const steps = [
        () => callEvents('ui', { action: 'set_title', title: `Owner renamed ${tag}` }),
        () =>
          callEvents('ui', {
            action: 'set_placement',
            placement: tag.endsWith('2') ? 'retired' : 'backlog',
          }),
        () => textEvents(`Owner finished ${tag}.`),
      ];
      sse(res, [...steps[Math.min(outputs.length, steps.length - 1)](), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('skill priority fixture')) {
      sse(res, [
        ...(outputs.length
          ? textEvents('Skill loaded.')
          : callEvents('skill_use', { name: 'z-loaded' })),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('streamed command fixture') && !outputs.length) {
      const item = {
        type: 'function_call',
        id: `fc_${randomUUID()}`,
        call_id: `call_${randomUUID()}`,
        name: 'bash',
        arguments: '',
      };
      const body = JSON.stringify({
        command: "sleep 1; printf 'eager command\\n'",
        description: 'Stream command arguments',
      });
      sse(res, [
        { type: 'response.output_item.added', output_index: 0, item },
        {
          type: 'response.function_call_arguments.delta',
          item_id: item.id,
          delta: body.slice(0, 34),
        },
      ]);
      if (!(await waitForGate('streamed-command', res))) return;
      sse(res, [
        { type: 'response.function_call_arguments.delta', item_id: item.id, delta: body.slice(34) },
        { type: 'response.output_item.done', output_index: 0, item: { ...item, arguments: body } },
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('activity placeholder fixture')) {
      const empty = { type: 'message', id: `msg_${randomUUID()}`, role: 'assistant', content: [] };
      sse(res, [{ type: 'response.output_item.added', output_index: 0, item: empty }]);
      await new Promise((resolve) => setTimeout(resolve, 2000));
      if (res.destroyed) return;
      sse(res, [{ type: 'response.output_item.done', output_index: 0, item: empty }]);
      const events = textEvents('Finished.');
      const done = events.findIndex((event) => event.type === 'response.output_item.done');
      sse(res, events.slice(0, done));
      await new Promise((resolve) => setTimeout(resolve, 2000));
      if (res.destroyed) return;
      sse(res, events.slice(done, done + 2));
      await new Promise((resolve) => setTimeout(resolve, 2000));
      if (res.destroyed) return;
      sse(res, events.slice(done + 2, -1));
      await new Promise((resolve) => setTimeout(resolve, 2000));
      if (res.destroyed) return;
      sse(res, [events.at(-1), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('reasoning dots fixture')) {
      const events = textEvents('Finished.');
      sse(res, events.slice(0, 2));
      await new Promise((resolve) => setTimeout(resolve, 3000));
      if (res.destroyed) return;
      sse(res, events.slice(2, 4));
      await new Promise((resolve) => setTimeout(resolve, 2000));
      if (res.destroyed) return;
      sse(res, [...events.slice(4), completed()]);
      res.end();
      return;
    }
    // A turn a peer event starts that thinks and ends with a reply that says
    // nothing, as a quiet coordinator's does. Peer events arrive as a developer message.
    const answered = input.findLastIndex((item) => item.role === 'assistant' || item.call_id);
    if (
      input
        .slice(answered + 1)
        .some(
          (item) =>
            item.type === 'message' &&
            item.role === 'developer' &&
            userText(item).includes('quiet turn fixture'),
        )
    ) {
      const events = textEvents('');
      const thought = events.findIndex((event) => event.type === 'response.output_item.done');
      sse(res, events.slice(0, thought));
      // Thinking takes a moment, so the work has a length to show.
      await new Promise((resolve) => setTimeout(resolve, 2000));
      if (res.destroyed) return;
      sse(res, [...events.slice(thought), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('thought grouping fixture')) {
      sse(res, textEvents(''));
      const events = textEvents('Visible boundary.');
      const thought = events.findIndex((event) => event.type === 'response.output_item.done');
      sse(res, events.slice(0, thought));
      await new Promise((resolve) => setTimeout(resolve, 3000));
      if (res.destroyed) return;
      const empty = {
        type: 'message',
        id: `msg_${randomUUID()}`,
        role: 'assistant',
        content: [{ type: 'output_text', text: ' \n\t' }],
      };
      sse(res, [
        ...events.slice(thought),
        ...callEvents('read_thread', {}).slice(0, 3),
        { type: 'response.output_item.added', output_index: 0, item: empty },
        { type: 'response.output_item.done', output_index: 0, item: empty },
        ...callEvents('read_thread', {}).slice(0, 3),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('edit trace fixture')) {
      const steps = [
        ['write_file', { path: 'trace-a.txt', content: 'before\n' }],
        ['edit_file', { path: 'trace-a.txt', old_string: 'before', new_string: 'after' }],
        ['read_file', { path: 'trace-a.txt' }],
        ['write_file', { path: 'trace-b.txt', content: 'second\n' }],
        ['write_file', { path: 'trace-c.txt', content: 'third\n' }],
      ];
      const step = steps[outputs.length];
      if (step) {
        sse(res, [...callEvents(...step), completed()]);
      } else {
        const events = textEvents(result('Edits finished.'));
        const thought = events.findIndex((event) => event.type === 'response.output_item.done');
        sse(res, events.slice(0, thought));
        await new Promise((resolve) => setTimeout(resolve, 3000));
        if (res.destroyed) return;
        sse(res, [...events.slice(thought), completed()]);
      }
      res.end();
      return;
    }
    if (prompt.includes('peer wait recipient fixture')) {
      if (!(await waitForGate('peer-wait-recipient', res))) return;
      sse(res, [...textEvents('Peer request finished.'), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('gated fixture ')) {
      const name = prompt.split('gated fixture ')[1].trim().split(/\s/)[0];
      if (!(await waitForGate(name, res))) return;
      sse(res, [
        ...(outputs.length
          ? textEvents(`Gated fixture ${name} finished.`)
          : callEvents('read_thread', {})),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('peer wait caller fixture')) {
      sse(res, [...textEvents('Caller turn finished.'), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('delegation lifecycle fixture')) {
      const done = outputs.filter((output) => !output.includes('still running'));
      const helper = done[0] && JSON.parse(done[0]).id;
      const step = outputs.at(-1)?.includes('still running')
        ? textEvents('Waiting for delegated work.')
        : done.length === 0
          ? callEvents('warp', {
              op: 'spawn',
              title: 'Delegated child',
              prompt: 'delegated child fixture',
            })
          : done.length === 1
            ? callEvents('warp', { op: 'wait', threads: [helper], timeout_minutes: 1 })
            : textEvents('Delegated result is ready for review.');
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    // Works without end, one short read at a time, until its warp's budget stops it.
    if (/warp budget fixture|token budget was raised/.test(prompt)) {
      sse(res, [...callEvents('read_file', { path: 'README.md' }), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('warp lead fixture')) {
      const done = outputs.filter((output) => !output.includes('still running'));
      const helper = done[0] && JSON.parse(done[0]).id;
      const step = outputs.at(-1)?.includes('still running')
        ? textEvents('Waiting for the helper.')
        : [
            () =>
              callEvents('warp', {
                op: 'spawn',
                title: 'Warp helper',
                prompt: 'warp helper fixture',
              }),
            () => callEvents('warp', { op: 'wait', threads: [helper], timeout_minutes: 1 }),
            () =>
              callEvents('warp', {
                op: 'send',
                kind: 'request',
                thread: helper,
                text: 'warp note fixture',
              }),
            () => callEvents('warp', { op: 'wait', threads: [helper], timeout_minutes: 1 }),
            () => callEvents('warp', { op: 'finish', thread: helper }),
            () => textEvents(`Helper settled: ${JSON.parse(done[3]).threads[0].settled}`),
          ][done.length]();
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.includes('thread mention fixture')) {
      sse(res, [...textEvents(`Model saw:\n${prompt}`), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('Delegated detail')) {
      sse(res, [...textEvents(`Delivered answer:\n${prompt}`, 'final_answer'), completed()]);
      res.end();
      return;
    }
    if (prompt.startsWith('inspect thread fixture ')) {
      const id = prompt.slice('inspect thread fixture '.length).trim();
      const done = outputs.filter((output) => !output.includes('still running'));
      const views = ['records', 'state', 'transcript'];
      const step =
        done.length < views.length
          ? callEvents('read_thread', { id, view: views[done.length] })
          : textEvents('Thread inspection complete.');
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.startsWith('delegated answer fixture ')) {
      const thread = prompt.slice('delegated answer fixture '.length).trim();
      const done = outputs.filter((output) => !output.includes('still running'));
      let step;
      if (done.length === 0) {
        step = callEvents('answer_question', { action: 'read', thread });
      } else if (done.length === 1) {
        const { question } = JSON.parse(done[0]);
        const answers = Object.fromEntries(
          question.request.questions.map((entry) => [
            entry.id,
            {
              selected: entry.options.slice(0, 1),
              text: 'Delegated detail',
              skipped: false,
            },
          ]),
        );
        step = callEvents('answer_question', {
          action: 'answer',
          thread,
          id: question.id,
          answers,
        });
      } else {
        step = textEvents('Delegated answers submitted.');
      }
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.startsWith('state fixture')) {
      const args = JSON.parse(prompt.slice('state fixture'.length).trim() || '{}');
      const names = (request.tools ?? []).map((tool) => tool.name);
      const step = outputs.length
        ? textEvents(`State:\n${outputs.at(-1)}`)
        : names.includes('state')
          ? callEvents('state', args)
          : textEvents(`Tools: ${names.sort().join(', ')}`);
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.includes('You went idle with an open task:')) {
      const step = !outputs.length
        ? callEvents('pr_status', {})
        : textEvents(
            /\bpending: \S/.test(outputs.at(-1)) ? 'Still waiting.' : 'PR checks passed; done.',
          );
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.includes('open task fixture ') || prompt.includes('open task watch fixture ')) {
      const watching = prompt.includes('open task watch fixture ');
      const url = prompt
        .split(watching ? 'open task watch fixture ' : 'open task fixture ')[1]
        .trim()
        .split(/\s/)[0];
      const step =
        outputs.length === 0
          ? callEvents('attach_pr', { url })
          : watching && outputs.length === 1
            ? callEvents('watch_pr', { url, timeout_minutes: 1 })
            : textEvents(watching ? 'Checks settled; done.' : 'Waiting.');
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.includes('attach pr fixture ')) {
      const url = prompt.split('attach pr fixture ')[1].trim().split(/\s/)[0];
      const step = outputs.length
        ? textEvents(`Attached:\n${outputs.at(-1)}`)
        : callEvents('attach_pr', { url });
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.startsWith('watch fixture ')) {
      const target = prompt.slice('watch fixture '.length).trim();
      const lastUser = input.findLastIndex(isUserPrompt);
      const digest = input
        .slice(lastUser + 1)
        .filter((item) => item.type === 'message' && item.role === 'developer')
        .map((item) => item.content.map((part) => part.text ?? '').join(''))
        .find((text) => text.includes('"kind":"watch"'));
      const step = digest
        ? textEvents(`Watch digest received:\n${digest.slice(digest.indexOf('['))}`)
        : outputs.length
          ? textEvents('Watching.')
          : target === 'all'
            ? callEvents('watch', { op: 'subscribe', scope: 'all' })
            : target.startsWith('warp:')
              ? callEvents('watch', {
                  op: 'subscribe',
                  scope: 'warp',
                  target: target.slice('warp:'.length),
                })
              : callEvents('watch', { op: 'subscribe', scope: 'thread', target });
      sse(res, [...step, completed()]);
      res.end();
      return;
    }
    if (prompt.includes('question history probe')) {
      const answers = input.filter(
        (item) =>
          item.type === 'message' &&
          item.role === 'user' &&
          item.content?.some((part) => part.text?.includes('Answers to your questions')),
      ).length;
      sse(res, [...textEvents(`Model history holds ${answers} answer messages.`), completed()]);
      res.end();
      return;
    }
    if (prompt === 'question scroll fixture') {
      const questions = [
        {
          question: 'Which lines should the scroll fixture print?',
          options: ['Numbered lines', 'Blank lines'],
          multiple: false,
        },
      ];
      sse(res, [
        ...(outputs.length
          ? textEvents('I asked on Needs you.', 'final_answer')
          : callEvents('ask_question', { questions })),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt === 'write approval fixture') {
      const waiting = outputs.some((output) => output.includes('still running'));
      if (outputs.length && !waiting && !(await waitForGate('write-reply', res))) return;
      const events = outputs.length
        ? textEvents(waiting ? 'Waiting for permission to write.' : 'The file is ready.')
        : callEvents('write_file', { path: 'approved.txt', content: 'Ready.\n' });
      sse(res, [...events, completed()]);
      res.end();
      return;
    }
    if (prompt === 'updates live prose fixture') {
      const hasFinal = input.some(
        (item) =>
          item.type === 'message' && item.role === 'assistant' && item.phase === 'final_answer',
      );
      if (!outputs.length) {
        sse(res, [
          ...callEvents('notify_user', { message: 'The first check passed. Work continues.' }),
          completed(),
        ]);
      } else if (outputs.length === 1) {
        sse(res, [
          ...textEvents(
            'I am comparing the implementation against the recorded behavior.\n\nThe event stream includes completed calls and peer updates.\n\nThe answer will name what still needs a decision.',
            'commentary',
          ),
          ...textEvents(
            'The branch is ready. Two decisions need your attention.\n\n1. Approve the reviewed change.\n2. Choose when to release it.\n\nI will keep watching the remaining checks.',
            'commentary',
          ),
          ...callEvents('bash', {
            command: `curl --silent --show-error --fail --max-time 30 --request PUT http://127.0.0.1:${server.address().port}/test/gates/updates-live-tool`,
            description: 'Keep working while the answer stays visible',
          }),
          completed(),
        ]);
      } else {
        if (!hasFinal && !(await waitForGate('updates-live-final', res))) return;
        sse(res, [
          ...(hasFinal ? [] : textEvents('The remaining check passed.', 'final_answer')),
          completed(),
        ]);
      }
      res.end();
      return;
    }
    if (prompt === 'updates view fixture') {
      const step = outputs.length;
      sse(res, [
        ...(step === 0
          ? [
              ...textEvents('Checking the queue before acting.', 'commentary'),
              ...callEvents('read_thread', {}),
            ]
          : step === 1
            ? callEvents('notify_user', { message: 'The rollout finished without errors.' })
            : textEvents('Nothing else needs your attention.', 'final_answer')),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('question fixture') || prompt.includes('question batch fixture')) {
      const questions = prompt.includes('question batch fixture')
        ? [
            { question: 'Choose a direction', options: ['First', 'Second'], multiple: false },
            { question: 'Choose checks', options: ['Unit', 'Native', 'Lint'], multiple: true },
            { question: 'Add details', options: [], multiple: false },
          ]
        : [
            {
              question: 'Should I implement these findings?',
              options: ['Implement it', 'Keep investigation only'],
              multiple: false,
            },
          ];
      sse(res, [
        ...(outputs.length
          ? textEvents('I asked on Needs you.', 'final_answer')
          : callEvents('ask_question', { questions })),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.startsWith('needs decision fixture ')) {
      const { needs, gate } = JSON.parse(prompt.slice('needs decision fixture '.length));
      if (outputs.length) {
        sse(res, textEvents('The decision is parked. I can continue other work.', 'commentary'));
        if (!(await waitForGate(gate, res, 60_000))) return;
        sse(res, [
          ...textEvents('The declaring request is complete.', 'final_answer'),
          completed(),
        ]);
      } else {
        sse(res, [
          ...callEvents('notify_user', { message: 'A decision needs your answer.', needs }),
          completed(),
        ]);
      }
      res.end();
      return;
    }
    if (prompt.startsWith('scripted fixture ')) {
      // Each model call plays the next step: optional commentary, then a tool call or the final answer.
      const steps = JSON.parse(prompt.slice('scripted fixture '.length));
      const step = steps[outputs.length] ?? { final: 'Done.' };
      sse(res, [
        ...(step.commentary ? textEvents(step.commentary, 'commentary') : []),
        ...(step.call
          ? callEvents(step.call.name, step.call.arguments)
          : textEvents(step.final, 'final_answer')),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt === 'background notification fixture') {
      const lastUser = input.findLastIndex(isUserPrompt);
      const notified = input
        .slice(lastUser + 1)
        .some((item) => item.type === 'function_call' && item.name === 'notify_user');
      sse(res, [
        ...(notified
          ? []
          : callEvents('notify_user', { message: 'The requested milestone is ready for review.' })),
        completed(),
      ]);
      res.end();
      return;
    }
    if (outputs.length) {
      if (outputs.some((o) => o.includes('still running'))) {
        sse(res, [...textEvents('Waiting for the running command.'), completed()]);
      } else {
        const note = outputs.map((o) => o.split('\n')[0]).join(' ');
        const events = textEvents(result(note));
        if (prompt.startsWith('watch the pr ')) {
          const firstDelta = events.findIndex(
            (event) => event.type === 'response.output_text.delta',
          );
          sse(res, events.splice(0, firstDelta + 1));
          await new Promise((resolve) => setTimeout(resolve, 500));
          if (res.destroyed) return;
        }
        sse(res, [...events, completed()]);
      }
      res.end();
      return;
    }
    const prUrl = prompt.match(/https:\/\/github\.com\/\S+\/pull\/\d+/)?.[0];
    if (prUrl && prompt.includes('watch the pr')) {
      sse(res, [...callEvents('watch_pr', { url: prUrl, timeout_minutes: 1 }), completed()]);
      res.end();
      return;
    }
    if (prUrl && prompt.includes('merge the pr')) {
      sse(res, [...callEvents('merge_pr', { url: prUrl }), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('remote command fixture')) {
      const command =
        'printf "written remotely\\n" > remote-note.txt; printf "%s|%s|%s\\n" "$RIVER_PILOT_FAKE_REMOTE" "$PWD" "$GH_TOKEN"';
      sse(res, [
        ...(outputs.length
          ? textEvents(`Remote said ${outputs[0]}`)
          : callEvents('bash', { command })),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('escaped tool fixture')) {
      const command = [
        `perl -MPOSIX -e 'POSIX::setsid(); open my $f, ">", "escaped.pid.tmp" or die; print $f $$; close $f; rename "escaped.pid.tmp", "escaped.pid" or die; exec @ARGV' sleep 600 & echo $$ > remote-hang.pid`,
        'exec sleep 600',
      ].join('; ');
      sse(res, [...callEvents('bash', { command }), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('remote hang fixture')) {
      sse(res, [
        ...(outputs.length
          ? textEvents(`Remote hang ended: ${outputs[0]}`)
          : callEvents('bash', { command: 'echo $$ > remote-hang.pid; exec sleep 600' })),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('list your tools')) {
      const names = (request.tools ?? []).map((tool) => tool.name).sort();
      sse(res, [...textEvents(`Tools: ${names.join(', ')}`), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('stream load fixture')) {
      // An agent that never stops: 64 KB of reply streamed over 16 s, then a
      // command printing for 2 s, then the same again on its result.
      const id = `msg_${randomUUID()}`;
      const message = { type: 'message', id, role: 'assistant' };
      sse(res, [
        { type: 'response.created', response: { id: `resp_${randomUUID()}` } },
        { type: 'response.output_item.added', output_index: 0, item: { ...message, content: [] } },
      ]);
      let text = '';
      for (let n = 0; n < 1600 && !res.destroyed; n++) {
        const delta = `token ${n} of a long streamed reply `.padEnd(40, '.');
        text += delta;
        sse(res, [{ type: 'response.output_text.delta', item_id: id, delta }]);
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
      if (res.destroyed) return;
      sse(res, [
        {
          type: 'response.output_item.done',
          output_index: 0,
          item: { ...message, content: [{ type: 'output_text', text }] },
        },
        ...callEvents('bash', {
          command: 'for i in $(seq 200); do echo "build line $i of the load"; sleep 0.01; done',
          description: 'Stream load',
        }).slice(1),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('send probe')) {
      sse(res, [...textEvents('Probe received.'), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('scroll fixture')) {
      const lines = Array.from({ length: 80 }, (_, index) => `Line ${index + 1}`).join('\n');
      sse(res, [...textEvents(`\`\`\`text\n${lines}\n\`\`\``), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('wide table fixture')) {
      const table = (columns, indent = '') =>
        [
          columns.map((column) => column.name),
          columns.map(() => '---'),
          columns.map((column) => column.value),
        ]
          .map((row) => `${indent}| ${row.join(' | ')} |`)
          .join('\n');
      const columns = (count) =>
        Array.from({ length: count }, (_, index) => ({
          name: `Column ${index + 1}`,
          value: `value ${index + 1}`,
        }));
      const reply = [
        'Tables of every width.',
        table([
          { name: 'State', value: 'Ready' },
          { name: 'Count', value: '2' },
        ]),
        table(columns(12)),
        table(columns(30)),
        `- A table in a list\n\n${table(columns(30), '  ')}`,
      ].join('\n\n');
      sse(res, [...textEvents(reply), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('queue tool fixture')) {
      sse(res, [
        ...callEvents('bash', {
          command: `curl --silent --show-error --fail --max-time 30 --request PUT http://127.0.0.1:${server.address().port}/test/gates/queue-tool && printf 'queue-tool-finished\\n'`,
          description: 'Finish the current task before queued work',
        }),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('stall turn')) {
      const events = textEvents(result('Stall turn finished.'));
      sse(res, events.slice(0, 2));
      if (!(await waitForGate(prompt, res, 10 * 60_000))) return;
      sse(res, [...events.slice(2), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('slow')) {
      const events = textEvents(result('Slow reply.'));
      const thought = events.findIndex((event) => event.type === 'response.output_item.done') + 1;
      sse(res, events.slice(0, thought));
      if (!(await waitForGate(prompt, res))) return;
      sse(res, [...events.slice(thought), completed()]);
      res.end();
      return;
    }
    if (prompt.includes('crash')) {
      sse(res, textEvents('partial').slice(0, 2));
      res.end();
      return;
    }
    if (prompt.includes('record fixture')) {
      sse(res, [
        ...callEvents('create_plan', {
          name: 'Agent plan',
          plan: '# Agent plan\n\nImplement the change.',
          overview: 'Initial plan from agent tool',
          todos: [{ id: 'implement', content: 'Implement the change' }],
        }),
        completed(),
      ]);
      res.end();
      return;
    }
    if (prompt.includes('approval')) {
      sse(res, [
        ...callEvents('bash', {
          command: 'cd /tmp && echo approval | tee /dev/null',
          description: 'Echo the approval marker',
        }),
        completed(),
      ]);
      res.end();
      return;
    }
    sse(res, [...textEvents(result('')), completed()]);
    res.end();
  });
});

server.listen(port, '127.0.0.1', () => {
  process.stdout.write(`${server.address().port}\n`);
});
