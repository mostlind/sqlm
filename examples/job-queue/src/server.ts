import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import express, { type Response } from 'express';
import pg from 'pg';
import {
  claimJobs,
  completeJob,
  enqueueJob,
  failJob,
  heartbeatJob,
  listJobs,
  notifyQueue,
  purgeCompletedJobs,
  queueStats,
  rescueStaleJobs,
  retryDeadJob,
} from './db/queries.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const rootDir = join(__dirname, '..');

// Load .env if present (Node 22+ built-in)
const envPath = join(rootDir, '.env');
if (existsSync(envPath) && typeof process.loadEnvFile === 'function') {
  process.loadEnvFile(envPath);
}

const PORT = Number(process.env.PORT ?? 3000);
const DATABASE_URL =
  process.env.DATABASE_URL ?? 'postgres://postgres:postgres@localhost:5432/postgres';
const CHANNEL = 'job_events';
const DEFAULT_QUEUE = 'default';

const pool = new pg.Pool({ connectionString: DATABASE_URL });

// Monotonic bigint ID generator (fits cleanly in Postgres BIGINT)
let idSeq = 0;
function nextJobId(): string {
  idSeq = (idSeq + 1) % 1000;
  return (BigInt(Date.now()) * 1000n + BigInt(idSeq)).toString();
}

interface JobPayload {
  label?: string;
  durationSeconds?: number;
  failAttempts?: number;
}

function parsePayload(raw: unknown): Required<JobPayload> {
  const obj = (raw && typeof raw === 'object' ? raw : {}) as JobPayload;
  return {
    label: typeof obj.label === 'string' && obj.label.trim() ? obj.label.trim() : 'sleep',
    durationSeconds:
      typeof obj.durationSeconds === 'number' && Number.isFinite(obj.durationSeconds)
        ? Math.max(0.2, Math.min(300, obj.durationSeconds))
        : 3,
    failAttempts:
      typeof obj.failAttempts === 'number' && Number.isFinite(obj.failAttempts)
        ? Math.max(0, Math.floor(obj.failAttempts))
        : 0,
  };
}

async function emitNotify(event: string): Promise<void> {
  await notifyQueue(pool, { channel: CHANNEL, payload: event });
}

// ============================================================================
// Configurable worker pool (wakes immediately on Postgres LISTEN notifications)
// ============================================================================

interface WorkerState {
  id: string;
  status: 'idle' | 'running' | 'stopping';
  jobId: string | null;
  startedAt: string | null;
}

class WorkerPool {
  private targetSize = 2;
  private nextId = 1;
  private workers = new Map<
    string,
    {
      state: WorkerState;
      stopRequested: boolean;
      wake: (() => void) | null;
    }
  >();

  constructor(initialSize: number) {
    this.setSize(initialSize);
  }

  getSize(): number {
    return this.targetSize;
  }

  snapshot(): WorkerState[] {
    return Array.from(this.workers.values()).map((w) => ({ ...w.state }));
  }

  setSize(size: number): void {
    const clamped = Math.max(0, Math.min(10, Math.floor(size)));
    this.targetSize = clamped;

    const active = Array.from(this.workers.values()).filter((w) => !w.stopRequested);
    if (active.length < clamped) {
      const toAdd = clamped - active.length;
      for (let i = 0; i < toAdd; i++) {
        this.spawnWorker();
      }
    } else if (active.length > clamped) {
      const toStop = active.length - clamped;
      // Prefer stopping idle workers first
      const sorted = [...active].sort((a, b) =>
        a.state.status === 'idle' && b.state.status !== 'idle' ? -1 : 1,
      );
      for (let i = 0; i < toStop; i++) {
        const w = sorted[i];
        w.stopRequested = true;
        if (w.state.status === 'running') {
          w.state.status = 'stopping';
        }
        w.wake?.();
      }
    }
  }

  wakeAll(): void {
    for (const w of this.workers.values()) {
      w.wake?.();
    }
  }

  private spawnWorker(): void {
    const id = `worker-${this.nextId++}`;
    const entry = {
      state: { id, status: 'idle', jobId: null, startedAt: null } as WorkerState,
      stopRequested: false,
      wake: null as (() => void) | null,
    };
    this.workers.set(id, entry);
    void this.runLoop(entry);
  }

  private waitForSignal(entry: { wake: (() => void) | null }, ms: number): Promise<void> {
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        entry.wake = null;
        resolve();
      }, ms);
      entry.wake = () => {
        clearTimeout(timer);
        entry.wake = null;
        resolve();
      };
    });
  }

  private async runLoop(entry: {
    state: WorkerState;
    stopRequested: boolean;
    wake: (() => void) | null;
  }): Promise<void> {
    while (!entry.stopRequested) {
      try {
        const claimed = await claimJobs(pool, {
          queue: DEFAULT_QUEUE,
          workerId: entry.state.id,
          batchSize: 1,
        });

        if (claimed.length === 0) {
          entry.state.status = 'idle';
          entry.state.jobId = null;
          entry.state.startedAt = null;
          // Sleep until Postgres LISTEN wakes us (or 1s safety tick for delayed retries)
          await this.waitForSignal(entry, 1000);
          continue;
        }

        const job = claimed[0];
        const { durationSeconds, failAttempts } = parsePayload(job.payload);
        entry.state.status = entry.stopRequested ? 'stopping' : 'running';
        entry.state.jobId = job.id;
        entry.state.startedAt = new Date().toISOString();
        await emitNotify(`claimed:${job.id}`);

        // Simulate work for `durationSeconds` while sending periodic heartbeats
        const totalMs = Math.round(durationSeconds * 1000);
        const start = Date.now();
        while (Date.now() - start < totalMs) {
          const remaining = totalMs - (Date.now() - start);
          await new Promise((r) => setTimeout(r, Math.min(remaining, 2000)));
          if (Date.now() - start < totalMs) {
            await heartbeatJob(pool, { id: job.id, workerId: entry.state.id });
          }
        }

        if (job.attempts <= failAttempts) {
          await failJob(pool, {
            id: job.id,
            workerId: entry.state.id,
            error: `Simulated failure on attempt ${job.attempts}/${job.maxAttempts}`,
            baseDelay: '2 seconds',
          });
          await emitNotify(`failed:${job.id}`);
        } else {
          await completeJob(pool, { id: job.id, workerId: entry.state.id });
          await emitNotify(`completed:${job.id}`);
        }

        entry.state.jobId = null;
        entry.state.startedAt = null;
        entry.state.status = entry.stopRequested ? 'stopping' : 'idle';
      } catch (err) {
        console.error(`[${entry.state.id}] loop error:`, err);
        await this.waitForSignal(entry, 1000);
      }
    }

    this.workers.delete(entry.state.id);
    broadcastState().catch(() => {});
  }
}

const workers = new WorkerPool(0);

// ============================================================================
// Live state snapshot & SSE fan-out backed by Postgres LISTEN / NOTIFY
// ============================================================================

const sseClients = new Set<Response>();
let listenConnected = false;

async function getStateSnapshot() {
  const [stats, jobs] = await Promise.all([
    queueStats(pool),
    listJobs(pool, { limit: 60 }),
  ]);
  return {
    now: new Date().toISOString(),
    listenConnected,
    poolSize: workers.getSize(),
    workers: workers.snapshot(),
    stats,
    jobs,
  };
}

let broadcastPending = false;
async function broadcastState(): Promise<void> {
  if (sseClients.size === 0 || broadcastPending) return;
  broadcastPending = true;
  try {
    const payload = JSON.stringify(await getStateSnapshot());
    for (const res of sseClients) {
      res.write(`data: ${payload}\n\n`);
    }
  } catch (err) {
    console.error('SSE broadcast error:', err);
  } finally {
    broadcastPending = false;
  }
}

async function startPgListener(): Promise<void> {
  const client = new pg.Client({ connectionString: DATABASE_URL });
  client.on('notification', () => {
    workers.wakeAll();
    void broadcastState();
  });
  client.on('error', (err) => {
    console.error('Postgres LISTEN client error:', err);
    listenConnected = false;
  });
  await client.connect();
  await client.query(`LISTEN ${CHANNEL}`);
  listenConnected = true;
  console.log(`Listening on Postgres channel "${CHANNEL}"`);
}

async function ensureSchema(): Promise<void> {
  const ddl = readFileSync(join(rootDir, '.sqlm', 'schema.sql'), 'utf8').replace(
    /create\s+table\s+jobs/i,
    'create table if not exists jobs',
  );
  await pool.query(ddl);
}

// ============================================================================
// Express app
// ============================================================================

const app = express();
app.use(express.json());
app.use(express.static(join(rootDir, 'public')));

app.get('/api/state', async (_req, res) => {
  try {
    res.json(await getStateSnapshot());
  } catch (err) {
    res.status(500).json({ error: String(err) });
  }
});

app.get('/api/events', async (req, res) => {
  res.setHeader('Content-Type', 'text/event-stream');
  res.setHeader('Cache-Control', 'no-cache');
  res.setHeader('Connection', 'keep-alive');
  res.flushHeaders();

  sseClients.add(res);
  try {
    const initial = JSON.stringify(await getStateSnapshot());
    res.write(`data: ${initial}\n\n`);
  } catch (err) {
    res.write(`event: error\ndata: ${JSON.stringify({ error: String(err) })}\n\n`);
  }

  req.on('close', () => {
    sseClients.delete(res);
  });
});

app.post('/api/jobs', async (req, res) => {
  try {
    const durationSeconds = Math.max(
      0.2,
      Math.min(300, Number(req.body?.durationSeconds ?? 3)),
    );
    const label =
      typeof req.body?.label === 'string' && req.body.label.trim()
        ? req.body.label.trim()
        : `${durationSeconds}s task`;
    const priority = Math.max(-100, Math.min(100, Math.floor(Number(req.body?.priority ?? 0))));
    const maxAttempts = Math.max(1, Math.min(10, Math.floor(Number(req.body?.maxAttempts ?? 3))));
    const failAttempts = Math.max(0, Math.floor(Number(req.body?.failAttempts ?? 0)));
    const count = Math.max(1, Math.min(25, Math.floor(Number(req.body?.count ?? 1))));

    const created = [];
    for (let i = 0; i < count; i++) {
      const rows = await enqueueJob(pool, {
        id: nextJobId(),
        queue: DEFAULT_QUEUE,
        kind: 'sleep',
        payload: {
          label: count > 1 ? `${label} #${i + 1}` : label,
          durationSeconds,
          failAttempts,
        },
        priority,
        maxAttempts,
        runAt: null,
      });
      created.push(...rows);
    }

    await emitNotify(`enqueued:${created.length}`);
    res.status(201).json({ created });
  } catch (err) {
    res.status(500).json({ error: String(err) });
  }
});

app.post('/api/pool', async (req, res) => {
  const size = Number(req.body?.size);
  if (!Number.isFinite(size)) {
    res.status(400).json({ error: 'size must be a number (0..10)' });
    return;
  }
  workers.setSize(size);
  await broadcastState();
  res.json({ poolSize: workers.getSize(), workers: workers.snapshot() });
});

app.post('/api/jobs/:id/retry', async (req, res) => {
  try {
    const rows = await retryDeadJob(pool, { id: req.params.id });
    await emitNotify(`retry:${req.params.id}`);
    res.json({ retried: rows });
  } catch (err) {
    res.status(500).json({ error: String(err) });
  }
});

app.post('/api/purge', async (_req, res) => {
  try {
    const rows = await purgeCompletedJobs(pool, { olderThan: '0 seconds' });
    await emitNotify(`purged:${rows.length}`);
    res.json({ purged: rows.length });
  } catch (err) {
    res.status(500).json({ error: String(err) });
  }
});

app.post('/api/rescue', async (_req, res) => {
  try {
    const rows = await rescueStaleJobs(pool, { lockTimeout: '15 seconds' });
    await emitNotify(`rescued:${rows.length}`);
    res.json({ rescued: rows.length });
  } catch (err) {
    res.status(500).json({ error: String(err) });
  }
});

async function main() {
  await ensureSchema();
  await startPgListener();
  workers.setSize(2);
  app.listen(PORT, () => {
    console.log(`sqlm job queue UI running at http://localhost:${PORT}`);
  });
}

main().catch((err) => {
  console.error('Failed to start server:', err);
  process.exit(1);
});
