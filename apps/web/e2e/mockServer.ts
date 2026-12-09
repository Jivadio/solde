// SPDX-License-Identifier: AGPL-3.0-or-later
// A throwaway server for the browser tests: it serves the built web app
// (`dist/`) and a scripted stand-in for the Solde connection API, with a
// real `text/event-stream` at `/api/v1/events`. It plays the sync engine's
// part: a sync asks for a one-time code shortly after it starts, and the
// challenge expires after `challengeTimeoutMs` (five minutes on a real
// server) into `needs_user_action`.
//
// Only fake data: the "bank" is the demo Fake Bank, and no credential or
// code ever leaves this process.
import { readFile } from 'node:fs/promises';
import {
  createServer,
  type IncomingMessage,
  type ServerResponse,
} from 'node:http';
import type { AddressInfo } from 'node:net';
import { extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';

const DIST = fileURLToPath(new URL('../dist/', import.meta.url));

const TYPES: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript',
  '.css': 'text/css',
  '.woff2': 'font/woff2',
  '.svg': 'image/svg+xml',
};

/** How the event stream behaves, like the proxies in front of Solde. */
export type StreamMode =
  /** Events flow as soon as they happen. */
  | 'live'
  /** Headers go out, then nothing: a proxy that buffers the stream. */
  | 'buffered'
  /** The proxy refuses the stream. */
  | 'refused';

export interface MockOptions {
  stream?: StreamMode;
  /** Delay between the sync starting and the bank asking for a code. */
  bankDelayMs?: number;
  /** How long a challenge waits for its answer. */
  challengeTimeoutMs?: number;
  /** The connection starts with a broken direct connector. */
  proposal?: 'switch' | 'set_up' | null;
}

const CONNECTION_ID = '00000000-0000-7000-8000-0000000000c1';
const CHALLENGE_ID = '00000000-0000-7000-8000-0000000000e1';
const ME = {
  user: {
    id: '00000000-0000-7000-8000-000000000001',
    name: 'Jane Doe',
    role: 'admin',
  },
  household: { id: '00000000-0000-7000-8000-0000000000aa', name: 'Doe family' },
  insecure_cookies: false,
};
const CONNECTORS = [
  {
    id: 'fake-bank',
    display_name: 'Fake Bank',
    setup_flow: 'fake-bank',
    stability: 'experimental',
    credential_fields: [
      {
        name: 'username',
        label: 'Username',
        kind: 'text',
        required: true,
        constraints: {},
      },
      {
        name: 'password',
        label: 'Password',
        kind: 'secret',
        required: true,
        constraints: {},
      },
    ],
  },
  {
    id: 'enable-banking',
    display_name: 'Enable Banking',
    setup_flow: 'enable-banking',
    stability: 'experimental',
    credential_fields: [
      {
        name: 'application_id',
        label: 'Application ID',
        kind: 'text',
        required: true,
        constraints: {},
      },
      {
        name: 'private_key',
        label: 'Private key',
        kind: 'signing_key',
        required: true,
        constraints: {},
      },
    ],
  },
];

type JobStatus =
  'queued' | 'running' | 'needs_user_action' | 'succeeded' | 'failed';

interface Job {
  id: string;
  connection_id: string;
  status: JobStatus;
  trigger: 'user_interactive';
  attempts: number;
  created_at: string;
  finished_at: string | null;
}

export class MockSolde {
  readonly options: Required<MockOptions>;
  /** Every code the "bank" received. */
  readonly answers: string[] = [];
  /** When the last challenge was raised (ms since epoch). */
  challengeRaisedAt = 0;
  /** `GET /connections` and `/challenge` reads, to see polling. */
  reads = 0;
  url = '';

  private job: Job | null = null;
  private latest: Job | null = null;
  private challenge: {
    id: string;
    connection_id: string;
    kind: 'one_time_code';
    url: null;
  } | null = null;
  private needsAction = false;
  private source: 'direct' | 'enable_banking' = 'direct';
  private proposal: 'switch' | 'set_up' | null;
  private jobs = 0;
  private timers: ReturnType<typeof setTimeout>[] = [];
  private streams = new Set<ServerResponse>();
  private server = createServer((req, res) => {
    this.route(req, res).catch(() => {
      res.statusCode = 500;
      res.end();
    });
  });

  constructor(options: MockOptions = {}) {
    this.options = {
      stream: 'live',
      bankDelayMs: 300,
      challengeTimeoutMs: 300_000,
      proposal: null,
      ...options,
    };
    this.proposal = this.options.proposal;
  }

  async start(): Promise<string> {
    await new Promise<void>((resolve) =>
      this.server.listen(0, '127.0.0.1', resolve),
    );
    const { port } = this.server.address() as AddressInfo;
    this.url = `http://127.0.0.1:${port}/`;
    return this.url;
  }

  async stop(): Promise<void> {
    for (const timer of this.timers) clearTimeout(timer);
    for (const stream of this.streams) stream.end();
    this.server.closeAllConnections();
    await new Promise((resolve) => this.server.close(resolve));
  }

  private later(ms: number, run: () => void) {
    this.timers.push(setTimeout(run, ms));
  }

  private emit(event: Record<string, unknown> & { type: string }) {
    if (this.options.stream !== 'live') return;
    for (const stream of this.streams) {
      stream.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
    }
  }

  private setJob(status: JobStatus) {
    if (!this.job) return;
    const jobId = this.job.id;
    this.job.status = status;
    if (status === 'succeeded' || status === 'failed') {
      this.job.finished_at = new Date().toISOString();
      this.latest = this.job;
      this.job = null;
    }
    this.emit({
      type: 'job',
      connection_id: CONNECTION_ID,
      job_id: jobId,
      status,
    });
  }

  private connection() {
    return {
      id: CONNECTION_ID,
      connector_id: 'fake-bank',
      source: this.source,
      schedule: {
        interval_seconds: 21600,
        enabled: true,
        next_run_at: '2026-11-10T16:00:00.000000Z',
      },
      active_job: this.job,
      latest_job: this.job ?? this.latest,
      challenge: this.challenge,
      needs_user_action: this.needsAction,
      proposal: this.proposal
        ? { offer: this.proposal, broken_since: '2026-11-09T00:00:00Z' }
        : null,
    };
  }

  /** The engine's side of a user-initiated sync. */
  private sync(): Job {
    if (!this.job) {
      this.jobs += 1;
      this.job = {
        id: `00000000-0000-7000-8000-${String(this.jobs).padStart(12, '0')}`,
        connection_id: CONNECTION_ID,
        status: 'queued',
        trigger: 'user_interactive',
        attempts: 0,
        created_at: new Date().toISOString(),
        finished_at: null,
      };
    }
    this.needsAction = false;
    this.setJob('queued');
    const job = this.job;
    this.later(50, () => this.setJob('running'));
    this.later(this.options.bankDelayMs, () => {
      this.challenge = {
        id: `${CHALLENGE_ID.slice(0, -1)}${this.jobs}`,
        connection_id: CONNECTION_ID,
        kind: 'one_time_code',
        url: null,
      };
      this.challengeRaisedAt = Date.now();
      this.emit({
        type: 'challenge_raised',
        connection_id: CONNECTION_ID,
        challenge: this.challenge,
      });
      const waiting = this.challenge.id;
      this.later(this.options.challengeTimeoutMs, () => {
        if (this.challenge?.id !== waiting) return;
        this.challenge = null;
        this.emit({
          type: 'challenge_expired',
          connection_id: CONNECTION_ID,
          challenge_id: waiting,
        });
        this.needsAction = true;
        this.setJob('needs_user_action');
        this.emit({
          type: 'needs_user_action',
          connection_id: CONNECTION_ID,
          job_id: job.id,
          reason: 'challenge_expired',
        });
      });
    });
    return job;
  }

  private async route(req: IncomingMessage, res: ServerResponse) {
    const url = new URL(req.url ?? '/', 'http://localhost');
    const path = url.pathname;
    if (!path.startsWith('/api/')) return this.file(path, res);
    const body = await new Promise<string>((resolve) => {
      let text = '';
      req.on('data', (chunk: Buffer) => (text += chunk.toString()));
      req.on('end', () => resolve(text));
    });
    const send = (status: number, data?: unknown) => {
      res.writeHead(
        status,
        data === undefined ? {} : { 'Content-Type': 'application/json' },
      );
      res.end(data === undefined ? undefined : JSON.stringify(data));
    };
    const api = path.replace(/^\/api\/v1/, '');
    const method = req.method ?? 'GET';

    if (api === '/events') {
      if (this.options.stream === 'refused') return send(502);
      res.writeHead(200, {
        'Content-Type': 'text/event-stream',
        'Cache-Control': 'no-store',
      });
      res.flushHeaders();
      this.streams.add(res);
      req.on('close', () => this.streams.delete(res));
      if (this.options.stream === 'live') {
        res.write('event: ready\ndata: {"type":"ready"}\n\n');
      }
      return;
    }
    if (method === 'GET' && api === '/meta') {
      return send(200, {
        api_version: 1,
        min_client_version: '0.0.0',
        bootstrapped: true,
      });
    }
    if (method === 'GET' && api === '/me') return send(200, ME);
    if (method === 'GET' && api === '/accounts') return send(200, []);
    if (method === 'GET' && api === '/categories') return send(200, []);
    if (method === 'GET' && api === '/categories/manage') return send(200, []);
    if (method === 'GET' && api === '/connectors') return send(200, CONNECTORS);
    if (method === 'GET' && api === '/connections') {
      this.reads += 1;
      return send(200, [this.connection()]);
    }
    if (method === 'GET' && api === `/connections/${CONNECTION_ID}/challenge`) {
      this.reads += 1;
      return this.challenge ? send(200, this.challenge) : send(204);
    }
    if (method === 'POST' && api === `/connections/${CONNECTION_ID}/sync`) {
      if (this.job?.status === 'running') {
        return send(409, { code: 'sync_conflict', message: 'conflict' });
      }
      return send(202, this.sync());
    }
    if (
      method === 'POST' &&
      api === `/connections/${CONNECTION_ID}/proposal/dismiss`
    ) {
      this.proposal = null;
      return send(204);
    }
    const answer = /^\/challenges\/([^/]+)\/answer$/.exec(api);
    if (method === 'POST' && answer) {
      if (!this.challenge || this.challenge.id !== answer[1]) {
        return send(404, { code: 'not_found', message: 'not found' });
      }
      const waiting = this.challenge.id;
      this.answers.push(String(JSON.parse(body).answer));
      this.challenge = null;
      this.emit({
        type: 'challenge_answered',
        connection_id: CONNECTION_ID,
        challenge_id: waiting,
      });
      this.later(100, () => this.setJob('succeeded'));
      return send(204);
    }
    return send(404, { code: 'not_found', message: 'not found' });
  }

  private async file(path: string, res: ServerResponse) {
    const relative = normalize(path === '/' ? 'index.html' : path.slice(1));
    if (relative.startsWith('..')) {
      res.statusCode = 404;
      return res.end();
    }
    try {
      const data = await readFile(join(DIST, relative));
      res.writeHead(200, {
        'Content-Type': TYPES[extname(relative)] ?? 'application/octet-stream',
      });
      res.end(data);
    } catch {
      res.statusCode = 404;
      res.end();
    }
  }
}
