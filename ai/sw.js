/* Petros local AI server inside petros-download.
 *
 * Adapted from petros-ai-api (https://github.com/pedrammokarrami/petros-ai-api):
 * its /get-ai local server runs in the browser as a service worker, one
 * instance per visitor with its own URL and locally generated key, and answers
 * OpenAI-compatible requests on the device — the routing and answer calls go
 * straight from this browser to the keyless upstreams (GrexLabs router, then
 * Pollinations), never through the petros-download server.
 *
 * Registered at ./ai/sw.js with scope ./ai/, it serves:
 *   GET  <scope>u/<instance>/v1/models
 *   POST <scope>u/<instance>/v1/chat/completions   (plain and SSE streaming)
 */

'use strict';

var CONFIG_CACHE = 'petros-download-ai-config-v1';
var GREX_BASE = 'https://www.grexlabs.in/api/v1';
var GREX_ROUTER_MODEL = 'deepseek/deepseek-v4:free';
var GREX_MODEL = 'deepseek/deepseek-v4:free';
var POLLINATIONS_BASE = 'https://text.pollinations.ai';
var POLLINATIONS_MODEL = 'openai-fast';
var ROUTER_TIMEOUT_MS = 12000;
var PROVIDER_TIMEOUT_MS = 30000;

var ROUTER_PROMPT = [
  'You are the routing model inside Petros local server. You do not answer the task: choose the single BEST target model from ALLOWED_MODELS.',
  'Coding, debugging, maths, planning or multi-step logic: choose deepseek/deepseek-v4:free.',
  'Trivial tasks only (greetings, one-word answers): openai-fast is acceptable.',
  'Only choose an exact id from ALLOWED_MODELS.',
  'Return ONLY one valid JSON object with no markdown: {"model":"<exact id>","reason":"<short reason, max 20 words>"}',
].join('\n');

function scopePath() {
  var scope = self.registration && self.registration.scope ? self.registration.scope : self.location.href;
  return new URL(scope).pathname;
}

self.addEventListener('install', function () {
  self.skipWaiting();
});

self.addEventListener('activate', function (event) {
  event.waitUntil(self.clients.claim());
});

self.addEventListener('message', function (event) {
  var data = event.data || {};
  if (data.type === 'petros-local-ping') {
    var reply = event.ports && event.ports[0];
    if (reply) reply.postMessage({ ok: true, scope: scopePath() });
    return;
  }
  if (data.type !== 'petros-local-config' || !data.instanceId || !data.apiKey) return;
  var port = event.ports && event.ports[0];
  event.waitUntil(
    saveConfig(String(data.instanceId), String(data.apiKey))
      .then(function () { if (port) port.postMessage({ ok: true }); })
      .catch(function () { if (port) port.postMessage({ ok: false }); })
  );
});

function configKey(instanceId) {
  return self.location.origin + scopePath() + '__config__/' + instanceId;
}

function saveConfig(instanceId, apiKey) {
  return caches.open(CONFIG_CACHE).then(function (cache) {
    return cache.put(
      configKey(instanceId),
      new Response(JSON.stringify({ apiKey: apiKey }), { headers: { 'Content-Type': 'application/json' } })
    );
  });
}

function loadConfig(instanceId) {
  return caches.open(CONFIG_CACHE).then(function (cache) {
    return cache.match(configKey(instanceId));
  }).then(function (response) {
    if (!response) return null;
    return response.json().catch(function () { return null; });
  });
}

function corsHeaders() {
  return {
    'Access-Control-Allow-Origin': '*',
    'Access-Control-Allow-Methods': 'GET, POST, OPTIONS',
    'Access-Control-Allow-Headers': 'Authorization, Content-Type, Idempotency-Key, X-Request-Id',
  };
}

function mergeHeaders(base, extra) {
  var out = {};
  Object.keys(base || {}).forEach(function (key) { out[key] = base[key]; });
  Object.keys(extra || {}).forEach(function (key) { out[key] = extra[key]; });
  return out;
}

function jsonResponse(status, body, extra) {
  return new Response(JSON.stringify(body), {
    status: status,
    headers: mergeHeaders({ 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store' }, mergeHeaders(corsHeaders(), extra)),
  });
}

function apiError(status, code, message, type, param) {
  return jsonResponse(status, {
    error: { message: message, type: type || 'api_error', param: param === undefined ? null : param, code: code },
  });
}

function randomHex(prefix, bytes) {
  var arr = new Uint8Array(bytes);
  crypto.getRandomValues(arr);
  return prefix + Array.prototype.map.call(arr, function (b) {
    return ('0' + b.toString(16)).slice(-2);
  }).join('');
}

function constantTimeEqual(a, b) {
  a = String(a);
  b = String(b);
  var diff = a.length ^ b.length;
  var len = Math.max(a.length, b.length);
  for (var i = 0; i < len; i++) diff |= (a.charCodeAt(i) || 0) ^ (b.charCodeAt(i) || 0);
  return diff === 0;
}

function contentText(value) {
  if (typeof value === 'string') return value;
  if (Array.isArray(value)) {
    return value.map(function (part) {
      if (typeof part === 'string') return part;
      if (part && typeof part.text === 'string') return part.text;
      return '';
    }).join('');
  }
  return '';
}

function modelCatalog() {
  var created = Math.floor(Date.now() / 1000);
  return [
    { id: 'petros-auto', object: 'model', created: created, owned_by: 'petros-download', petros: { role: 'auto-router', local: true } },
    { id: POLLINATIONS_MODEL, object: 'model', created: created, owned_by: 'petros-download', petros: { provider: 'pollinations', local: true } },
    { id: GREX_MODEL, object: 'model', created: created, owned_by: 'petros-download', petros: { provider: 'grexlabs', local: true } },
  ];
}

self.addEventListener('fetch', function (event) {
  var url = new URL(event.request.url);
  if (url.origin !== self.location.origin) return;
  var base = scopePath();
  if (url.pathname.indexOf(base) !== 0) return;
  var match = url.pathname.slice(base.length).match(/^u\/([a-z0-9]{8,64})\/v1(\/.*)?$/);
  if (!match) return;
  if (event.request.method === 'OPTIONS') {
    event.respondWith(new Response(null, { status: 204, headers: corsHeaders() }));
    return;
  }
  event.respondWith(handleApi(event.request, match[1], match[2] || ''));
});

async function handleApi(request, instanceId, rest) {
  var config = await loadConfig(instanceId);
  if (!config) {
    return apiError(401, 'local_server_not_initialized', 'Open the petros-download page in this browser to start the local AI server.', 'invalid_request_error');
  }
  var authorization = request.headers.get('Authorization') || '';
  var tokenMatch = authorization.match(/^Bearer\s+(.+)$/i);
  if (!tokenMatch) {
    return apiError(401, 'invalid_api_key', "You didn't provide an API key. Send it in the Authorization: Bearer header.", 'invalid_request_error');
  }
  if (!constantTimeEqual(tokenMatch[1].trim(), config.apiKey)) {
    return apiError(401, 'invalid_api_key', 'Incorrect API key provided.', 'invalid_request_error');
  }
  var path = rest.replace(/\/+$/, '');
  if (request.method === 'GET' && path === '/models') return jsonResponse(200, { object: 'list', data: modelCatalog() });
  if (request.method === 'GET' && (path === '' || path === '/')) {
    return jsonResponse(200, {
      object: 'petros.local', service: 'petros-download local ai', local: true, api_base: '/v1',
      endpoints: { chat_completions: 'POST /v1/chat/completions', models: 'GET /v1/models' },
    });
  }
  if (request.method === 'POST' && path === '/chat/completions') return handleChat(request);
  return apiError(404, 'not_found', 'The requested resource was not found.', 'invalid_request_error');
}

function normalizeMessages(raw) {
  if (!Array.isArray(raw) || !raw.length) return null;
  var allowedRoles = ['system', 'developer', 'user', 'assistant'];
  var out = [];
  for (var i = 0; i < raw.length; i++) {
    var item = raw[i];
    if (!item || typeof item !== 'object' || allowedRoles.indexOf(String(item.role)) < 0) return null;
    if (typeof item.content !== 'string' && !Array.isArray(item.content)) return null;
    if (typeof item.content === 'string' && !item.content.trim() && String(item.role) !== 'assistant') return null;
    out.push({ role: String(item.role), content: item.content });
  }
  return out;
}

async function handleChat(request) {
  var body = null;
  try { body = await request.json(); } catch (err) { body = null; }
  if (!body || typeof body !== 'object') return apiError(400, 'invalid_request', 'The request body is not valid JSON.', 'invalid_request_error');
  var messages = normalizeMessages(body.messages);
  if (!messages) return apiError(400, 'invalid_request', 'messages must be a non-empty array of valid chat messages.', 'invalid_request_error', 'messages');
  var requested = String(body.model || 'petros-auto').trim() || 'petros-auto';
  if (['petros-auto', POLLINATIONS_MODEL, GREX_MODEL].indexOf(requested) < 0) {
    return apiError(404, 'model_not_found', "The model '" + requested + "' does not exist.", 'invalid_request_error', 'model');
  }
  var maxTokens = 1024;
  if (body.max_tokens !== undefined && body.max_tokens !== null) {
    var parsedMax = Number(body.max_tokens);
    if (isFinite(parsedMax) && parsedMax >= 1) maxTokens = Math.max(1, Math.min(4096, Math.floor(parsedMax)));
  }
  var ctx = {
    requested: requested,
    messages: messages,
    maxTokens: maxTokens,
    temperature: typeof body.temperature === 'number' && body.temperature >= 0 && body.temperature <= 2 ? body.temperature : undefined,
    requestId: randomHex('req_', 12),
    started: Date.now(),
  };
  var result = await routeCompletion(ctx);
  if (!result.ok) return apiError(result.status || 502, result.code || 'upstream_error', result.message || 'Every provider failed.', 'api_error');
  if (body.stream === true) return streamResponse(result);
  return jsonResponse(200, completionBody(result, false));
}

async function routeCompletion(ctx) {
  var routerMeta = null;
  var order = [];
  if (ctx.requested === 'petros-auto') {
    var decision = await selectRouter(ctx);
    routerMeta = decision.meta;
    if (decision.selected) order.push(decision.selected);
    [POLLINATIONS_MODEL, GREX_MODEL].forEach(function (id) {
      if (order.indexOf(id) < 0) order.push(id);
    });
  } else {
    order.push(ctx.requested);
  }
  var failovers = [];
  var attempts = 0;
  var lastFailure = null;
  for (var i = 0; i < order.length; i++) {
    var model = order[i];
    attempts += 1;
    var attempt = await callModel(model, ctx);
    if (attempt.ok) {
      return {
        ok: true, requested: ctx.requested, provider: attempt.provider, model: model,
        content: attempt.content || '', finishReason: attempt.finishReason || 'stop', usage: attempt.usage,
        failover_from: failovers.slice(), attempts: attempts, elapsed_ms: Date.now() - ctx.started,
        request_id: ctx.requestId, router: routerMeta,
      };
    }
    failovers.push(model);
    lastFailure = attempt;
  }
  var rateLimited = lastFailure && lastFailure.status === 429;
  return { ok: false, status: rateLimited ? 429 : 502, code: rateLimited ? 'rate_limit_exceeded' : 'upstream_error', message: 'Every provider failed for this request.' };
}

function fetchWithTimeout(url, options, timeoutMs) {
  var controller = new AbortController();
  var timer = setTimeout(function () { controller.abort(); }, timeoutMs);
  return fetch(url, mergeHeaders(options || {}, { signal: controller.signal })).then(
    function (response) { clearTimeout(timer); return response; },
    function (error) { clearTimeout(timer); throw error; }
  );
}

async function callOpenAICompatible(spec) {
  var response;
  try {
    response = await fetchWithTimeout(
      spec.url,
      { method: 'POST', mode: 'cors', credentials: 'omit', headers: mergeHeaders({ 'Content-Type': 'application/json', Accept: 'application/json' }, spec.headers), body: JSON.stringify(spec.payload) },
      PROVIDER_TIMEOUT_MS
    );
  } catch (err) {
    return { ok: false, status: 0, error_class: 'network', provider: spec.provider };
  }
  var data = null;
  try { data = await response.json(); } catch (err) { data = null; }
  if (!response.ok) return { ok: false, status: response.status, error_class: response.status === 429 ? 'rate_limited' : 'http_error', provider: spec.provider };
  if (!data || typeof data !== 'object' || data.error) return { ok: false, status: response.status, error_class: 'invalid_response', provider: spec.provider };
  var choice = Array.isArray(data.choices) && data.choices[0] ? data.choices[0] : null;
  var message = choice && choice.message && typeof choice.message === 'object' ? choice.message : {};
  var content = contentText(message.content);
  if (!content) return { ok: false, status: response.status, error_class: 'empty_response', provider: spec.provider };
  var usageRaw = data.usage && typeof data.usage === 'object' ? data.usage : {};
  var promptTokens = Number(usageRaw.prompt_tokens) || 0;
  var completionTokens = Number(usageRaw.completion_tokens) || 0;
  return {
    ok: true, provider: spec.provider, content: content,
    finishReason: String((choice && choice.finish_reason) || 'stop'),
    usage: { prompt_tokens: promptTokens, completion_tokens: completionTokens, total_tokens: Number(usageRaw.total_tokens) || promptTokens + completionTokens },
  };
}

function buildUpstreamPayload(model, ctx) {
  var payload = { model: model, messages: ctx.messages, max_tokens: ctx.maxTokens, stream: false };
  if (ctx.temperature !== undefined) payload.temperature = ctx.temperature;
  return payload;
}

async function callModel(model, ctx) {
  if (model === POLLINATIONS_MODEL) {
    return callOpenAICompatible({
      provider: 'pollinations',
      url: POLLINATIONS_BASE + '/openai',
      payload: mergeHeaders(buildUpstreamPayload(POLLINATIONS_MODEL, ctx), { private: true, referrer: 'petros-download' }),
    });
  }
  if (model === GREX_MODEL) {
    return callOpenAICompatible({ provider: 'grexlabs', url: GREX_BASE + '/chat/completions', payload: buildUpstreamPayload(GREX_MODEL, ctx) });
  }
  return { ok: false, status: 404, error_class: 'unknown_model', provider: '' };
}

function taskSignal(ctx) {
  var latest = '';
  for (var i = ctx.messages.length - 1; i >= 0; i--) {
    if (String(ctx.messages[i].role) === 'user') {
      latest = contentText(ctx.messages[i].content).slice(0, 1200);
      break;
    }
  }
  return { message_count: ctx.messages.length, latest_user_text: latest };
}

function buildRouterPrompt(ctx) {
  return [
    'ALLOWED_MODELS (choose exactly one id; copy it character-for-character):',
    '- id: ' + POLLINATIONS_MODEL + ' | provider: pollinations | keyless fast general chat',
    '- id: ' + GREX_MODEL + ' | provider: grexlabs | keyless strong coding and reasoning',
    '',
    'TASK_SIGNAL:',
    JSON.stringify(taskSignal(ctx)),
    '',
    'Choose the SINGLE BEST target model for this task from ALLOWED_MODELS. Return ONLY the JSON object.',
  ].join('\n');
}

function parseRouterChoice(content, allowed) {
  var text = String(content || '').trim();
  if (!text) return '';
  var candidate = text;
  var fenced = text.match(/```(?:json)?\s*([\s\S]*?)```/i);
  if (fenced) candidate = fenced[1].trim();
  var data = null;
  [candidate, text].some(function (body) {
    try {
      var parsed = JSON.parse(body);
      if (parsed && typeof parsed === 'object') { data = parsed; return true; }
    } catch (err) {}
    var match = body.match(/\{[\s\S]*\}/);
    if (match) {
      try {
        var parsed2 = JSON.parse(match[0]);
        if (parsed2 && typeof parsed2 === 'object') { data = parsed2; return true; }
      } catch (err2) {}
    }
    return false;
  });
  if (data) {
    var keys = ['model', 'model_id', 'selected_model', 'choice', 'target'];
    for (var k = 0; k < keys.length; k++) {
      if (typeof data[keys[k]] === 'string' && allowed.indexOf(data[keys[k]].trim()) >= 0) return data[keys[k]].trim();
    }
  }
  for (var i = 0; i < allowed.length; i++) {
    var id = allowed[i];
    var escaped = id.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    if (new RegExp('(^|[^A-Za-z0-9._/:\\-])' + escaped + '($|[^A-Za-z0-9._/:\\-])', 'i').test(text)) return id;
  }
  return '';
}

async function askRouter(source, prompt, allowed) {
  try {
    var response = await fetchWithTimeout(
      source.url,
      {
        method: 'POST', mode: 'cors', credentials: 'omit',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        body: JSON.stringify({ model: source.model, messages: [{ role: 'system', content: ROUTER_PROMPT }, { role: 'user', content: prompt }], temperature: 0, max_tokens: 180, stream: false }),
      },
      ROUTER_TIMEOUT_MS
    );
    if (!response.ok) return { model: '', status: response.status };
    var data = await response.json().catch(function () { return null; });
    var choice = data && Array.isArray(data.choices) && data.choices[0] ? data.choices[0] : null;
    var content = choice && choice.message ? contentText(choice.message.content) : '';
    return { model: parseRouterChoice(content, allowed), status: response.status };
  } catch (err) {
    return { model: '', status: 0 };
  }
}

async function selectRouter(ctx) {
  var started = Date.now();
  var meta = { provider: 'grexlabs', model: GREX_ROUTER_MODEL, selected_model: '', reason: '', elapsed_ms: 0, error_class: 'router_failed' };
  var allowed = [POLLINATIONS_MODEL, GREX_MODEL];
  var prompt = buildRouterPrompt(ctx);
  var sources = [
    { provider: 'grexlabs', model: GREX_ROUTER_MODEL, url: GREX_BASE + '/chat/completions' },
    { provider: 'pollinations', model: POLLINATIONS_MODEL, url: POLLINATIONS_BASE + '/openai' },
  ];
  for (var i = 0; i < sources.length; i++) {
    var choice = await askRouter(sources[i], prompt, allowed);
    if (choice.model) {
      meta.provider = sources[i].provider;
      meta.model = sources[i].model;
      meta.selected_model = choice.model;
      meta.error_class = '';
      meta.elapsed_ms = Date.now() - started;
      return { selected: choice.model, meta: meta };
    }
  }
  meta.elapsed_ms = Date.now() - started;
  return { selected: '', meta: meta };
}

function completionBody(result, streaming) {
  return {
    id: 'chatcmpl-' + randomHex('', 12),
    object: 'chat.completion',
    created: Math.floor(Date.now() / 1000),
    model: result.model,
    choices: [{ index: 0, message: { role: 'assistant', content: result.content || '' }, finish_reason: result.finishReason || 'stop', logprobs: null }],
    usage: result.usage,
    petros: {
      request_id: result.request_id, requested_model: result.requested, provider: result.provider, model: result.model,
      failover_from: result.failover_from || [], attempts: result.attempts || 1, elapsed_ms: result.elapsed_ms || 0,
      stream: Boolean(streaming), local: true, router: result.router || undefined,
    },
  };
}

function streamResponse(result) {
  var body = completionBody(result, true);
  var encoder = new TextEncoder();
  var stream = new ReadableStream({
    start: function (controller) {
      function send(payload) {
        controller.enqueue(encoder.encode('data: ' + JSON.stringify(payload) + '\n\n'));
      }
      send({ id: body.id, object: 'chat.completion.chunk', created: body.created, model: body.model, choices: [{ index: 0, delta: { role: 'assistant', content: '' }, finish_reason: null }], petros: body.petros });
      var content = result.content || '';
      for (var i = 0; i < content.length; i += 200) {
        send({ id: body.id, object: 'chat.completion.chunk', created: body.created, model: body.model, choices: [{ index: 0, delta: { content: content.slice(i, i + 200) }, finish_reason: null }] });
      }
      send({ id: body.id, object: 'chat.completion.chunk', created: body.created, model: body.model, choices: [{ index: 0, delta: {}, finish_reason: body.choices[0].finish_reason }] });
      controller.enqueue(encoder.encode('data: [DONE]\n\n'));
      controller.close();
    },
  });
  return new Response(stream, { status: 200, headers: mergeHeaders({ 'Content-Type': 'text/event-stream; charset=utf-8', 'Cache-Control': 'no-cache' }, corsHeaders()) });
}
