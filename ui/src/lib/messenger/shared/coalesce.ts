// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// One read at a time, and one more after it. A burst of events (a relay
// came back on a bad link and sent all it held) asks for the same read
// hundreds of times: every ask that comes while the read waits or runs is
// folded into one more read after it, so two never run at once and the
// last state is always read.

export interface CoalesceOptions {
  /** How long an ask waits before its run starts, folding the asks of that time. */
  delay: number;
  /** The least time from the end of a run to the start of the next one; `delay` when not given. */
  gap?: number;
}

export interface Coalesced {
  /** A run is wanted: it starts after the delay, or once the run under way ended. */
  schedule(): void;
  /** What is waiting starts now (after the run under way, if one runs); nothing when nothing waits. */
  flush(): void;
  /** What waits is dropped; a run under way ends on its own. A later `schedule` works again. */
  cancel(): void;
  /** Whether a run waits or runs. */
  readonly busy: boolean;
}

/**
 * `work` run alone, never twice at once; asks fold as the header says. A run
 * that fails is as a run that ended: the next ask runs again.
 */
export function coalesce(work: () => Promise<unknown> | unknown, opts: CoalesceOptions): Coalesced {
  const gap = opts.gap ?? opts.delay;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let running = false;
  /** Asked while a run was under way: one more run after it. */
  let again = false;
  /** That one more run starts without a wait (`flush`). */
  let urgent = false;
  /** When the last run ended (ms of `Date.now`), `null` before the first. */
  let lastEnd: number | null = null;

  const arm = (wait: number) => {
    timer = setTimeout(fire, Math.max(0, wait));
  };

  function fire() {
    timer = null;
    running = true;
    again = false;
    urgent = false;
    let done: Promise<unknown>;
    try {
      done = Promise.resolve(work());
    } catch (e) {
      done = Promise.reject(e);
    }
    done
      .catch(() => {})
      .finally(() => {
        running = false;
        lastEnd = Date.now();
        if (!again) return;
        const now = urgent;
        again = false;
        urgent = false;
        if (now) fire();
        else arm(Math.max(opts.delay, gap));
      });
  }

  return {
    schedule() {
      if (timer) return;
      if (running) {
        again = true;
        return;
      }
      // A clock set back (the system's) makes no wait longer than the gap.
      const since = lastEnd === null ? Infinity : Math.max(0, Date.now() - lastEnd);
      arm(Math.max(opts.delay, gap - since));
    },
    flush() {
      if (running) {
        if (timer || again) {
          if (timer) clearTimeout(timer);
          timer = null;
          again = true;
          urgent = true;
        }
        return;
      }
      if (!timer) return;
      clearTimeout(timer);
      fire();
    },
    cancel() {
      if (timer) clearTimeout(timer);
      timer = null;
      again = false;
      urgent = false;
    },
    get busy() {
      return running || timer !== null || again;
    },
  };
}
