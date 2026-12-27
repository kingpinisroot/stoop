// One desktop at a time. Only the current or most recent task lives in memory.
import { randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { check, ConsentNeeded, recipient, type Consents, type Recipient } from "./consent.ts";
import { cancel, kill, report } from "./control.ts";
import { BLOCKED, BUSY, CANCELLED, KILLED, openDaemon, RpcError, type Daemon } from "./daemon.ts";
import { at_once } from "./instant.ts";
import { run, type Outcome, type Phase, type StepLog } from "./loop.ts";
import { STATE, type Providers } from "./providers.ts";
import type { Access } from "./tools.ts";

type Task = {
  task: string; access?: Access; provider?: string; turbo?: boolean;
  monitor?: number | "all"; window?: boolean; wait?: boolean;
};

type State = "running" | "done" | "stopped" | "cancelled" | "killed" | "error";
type Job = {
  job_id: string; state: State; phase: Phase | "starting" | null;
  task: string; access: Access; provider: string;
  steps: Pick<StepLog, "step" | "actions" | "total_ms" | "tokens">[];
  total_ms: number; tokens: StepLog["tokens"];
  outcome: Outcome | null; error: string | null; consent_required?: Recipient;
};
type Active = {
  job: Job; stop: AbortController; daemon?: Daemon;
  finished: Promise<void>; stopping?: Promise<boolean>; killed?: boolean; waiting?: string | number;
};

function result(structuredContent: object, isError = false) {
  // Snapshot before another call in the same batch can change the job.
  const text = JSON.stringify(structuredContent);
  return { content: [{ type: "text", text }], structuredContent: JSON.parse(text), isError };
}
const failed = (error: string) => result({ error }, true);

// Never forward HTTP error bodies or arbitrary exception messages. A provider can
// echo its Authorization header even in a successful response.
function redact(text: string) {
  for (const key of [process.env.DEEPSEEK_API_KEY, process.env.GEMINI_API_KEY, process.env.STOOP_CUSTOM_KEY]) {
    if (key?.trim()) text = text.replaceAll(key.trim(), "[redacted]");
  }
  return text.replace(/data:image\/[^;\s]+;base64,[a-z0-9+/=]+/gi, "[image]");
}

function record(job: Job, { step, actions, total_ms, tokens }: StepLog) {
  const counts = { input: 0, cached: 0, output: 0 };
  for (const name of ["input", "cached", "output"] as const) {
    if (Number.isSafeInteger(tokens[name]) && tokens[name] >= 0) counts[name] = tokens[name];
    job.tokens[name] += counts[name];
  }
  job.steps.push({
    step, total_ms, tokens: counts,
    actions: actions.map(({ label, result }) => ({
      label: label.startsWith("Type into ") ? "Type text" : redact(label).slice(0, 160),
      result: redact(result).slice(0, 200),
    })),
  });
}

const HOW = "Agree in the control center or start stoop mcp with --yes.";

export function jobs(providers: Providers, consents: Consents, yes: boolean) {
  const lifetime = new AbortController();
  let active: Active | undefined, last: Job | undefined, killing: ReturnType<typeof kill> | undefined;

  async function start({ task, access = "safe", provider: wanted, turbo, window, monitor, wait = true }: Task, request: string | number) {
    if (active) return result({ error: "Another task is running.", job_id: active.job.job_id }, true);
    if (killing) return failed("The kill switch is being activated.");
    const job: Job = {
      job_id: randomUUID(), state: "running", phase: "starting", task, access, provider: "instant",
      steps: [], total_ms: 0, tokens: { input: 0, cached: 0, output: 0 }, outcome: null, error: null,
    };
    last = job;
    const current: Active = { job, stop: new AbortController(), finished: Promise.resolve(), waiting: wait ? request : undefined };
    active = current;
    current.finished = perform();
    if (!wait && job.state === "running") return result({ job_id: job.job_id, state: job.state });
    await current.finished;
    return result(job, job.state !== "done");

    async function perform() {
      const start = performance.now(), { signal } = current.stop;
      let opened: Awaited<ReturnType<typeof openDaemon>> | undefined;
      try {
        const profile = turbo === undefined ? undefined : turbo ? "turbo" : "";
        const instant = at_once(task);
        if (!instant) job.provider = wanted ?? (turbo ? "gemini" : "default");
        const selected = instant ? undefined : providers.get(profile, wanted);
        if (selected) {
          job.provider = selected.choice;
          // Even a background start must report missing consent to its caller.
          const to = recipient(selected.choice, selected.provider);
          if (to && !yes && !consents.has(to)) throw new ConsentNeeded(to, HOW);
        }
        job.task = redact(task);
        mkdirSync(STATE, { recursive: true, mode: 0o700 });
        opened = await openDaemon(join(STATE, "stoopd.log"), lifetime.signal);
        signal.throwIfAborted();
        current.daemon = opened.daemon;
        const outcome = await run({
          task, access, monitor, window, signal, daemon: opened.daemon, provider: selected?.provider,
          consent: (provider) => check(consents, recipient(job.provider, provider), HOW, () => yes),
          phase: (phase) => job.phase = phase,
          report: (step) => record(job, step),
        });
        if (signal.aborted) return;
        job.outcome = { done: outcome.done, text: redact(outcome.text) };
        job.state = outcome.done ? "done" : "stopped";
      } catch (error) {
        const code = error instanceof RpcError ? error.code : undefined;
        if (code === KILLED) current.killed = true;
        if (current.killed || signal.aborted) return;
        job.state = code === CANCELLED ? "cancelled" : "error";
        if (error instanceof ConsentNeeded) {
          job.consent_required = { provider: error.recipient.provider, host: redact(error.recipient.host) };
          job.error = redact(error.message);
        } else if (code === BUSY) job.error = "stoopd is busy.";
        else if (code === BLOCKED) job.error = "Blocked by the hard guard.";
        else if (!opened) {
          const missing = error instanceof Error && /^(DEEPSEEK|GEMINI)_API_KEY is missing\./.exec(error.message);
          if (missing) {
            job.provider = missing[1].toLowerCase();
            job.error = `No API key configured for ${job.provider}.`;
          } else job.error = "Cannot start. Check stoop_providers and stoop_status.";
        } else job.error = "Task failed. Check the provider and stoopd.";
      } finally {
        if (current.stopping) await current.stopping;
        if (current.killed) {
          job.state = "killed";
          job.error = "Kill switch activated. Only a human can unlock stoopd.";
        } else if (signal.aborted || job.state === "cancelled") {
          job.state = "cancelled";
          job.error = "Cancelled.";
        }
        job.task = redact(task);
        job.total_ms = Math.round(performance.now() - start);
        job.phase = null;
        opened?.close();
        providers.close();
        active = undefined;
      }
    }
  }

  // Interrupt a stuck session.start, safety.confirm or session.stop as well as a model request.
  function interrupt(current: Active, emergency = false) {
    if (emergency) current.killed = true;
    current.stop.abort();
    current.stopping ??= (async () => {
      try {
        if (killing) await killing;
        else if (current.daemon) await cancel();
        return true;
      } catch {
        return false;
      } finally {
        current.daemon?.close();
      }
    })();
    return current.stopping;
  }

  return {
    start,
    cancelRequest(id: unknown) {
      if (active && active.waiting !== undefined && active.waiting === id) void interrupt(active);
    },
    status(id?: string) {
      if (!last || id !== undefined && last.job_id !== id) return failed("No matching task.");
      return result(last);
    },
    async cancel(id?: string) {
      const current = active;
      if (!current || id !== undefined && current.job.job_id !== id) return failed("No matching running task.");
      const confirmed = await interrupt(current);
      await current.finished;
      return confirmed ? result(current.job) : failed("Task interrupted, but stoopd did not confirm cancellation. Use stoop_kill.");
    },
    async kill() {
      const current = active;
      killing ??= kill().finally(() => killing = undefined);
      if (current) void interrupt(current, true);
      const answer = await killing;
      await current?.finished;
      return result({ message: answer.text, job: current?.job ?? null });
    },
    async daemon() {
      const { state } = await report();
      return result({ state, job: last ?? null });
    },
    providers() {
      const found = providers.describe(consents).map(({ name, active, key, consent, host }) =>
        ({ name, active, key, consent, host: host && redact(host) }));
      return result({ providers: found, active: found.find(({ active }) => active)?.name ?? null });
    },
    async close() {
      const current = active;
      if (current) {
        void interrupt(current);
        if (!current.daemon) lifetime.abort();
        await current.finished;
      }
      lifetime.abort();
      providers.close();
    },
  };
}

export const toolFailure = () => failed("Operation failed. Check stoopd and the provider configuration.");
