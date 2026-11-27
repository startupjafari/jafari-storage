// Prefetch scheduler: warms caches with likely-next media within the
// server's prefetch budget (bytes per minute, concurrency), which follows
// the node's load. Under pressure the budget drops to zero and prefetching
// stops by itself.

export class PrefetchScheduler {
  /**
   * @param {import('./client.js').JafariClient} client
   * @param {object} [options]
   * @param {(url: string, item: object) => Promise<number>} [options.load]
   *   fetches one item and returns the bytes transferred (default: fetch
   *   the delivery URL and drain the body)
   * @param {() => number} [options.now]
   */
  constructor(client, { load, now = () => Date.now() } = {}) {
    this.client = client;
    this.queue = [];
    this.running = 0;
    this.budget = null;
    this.budgetAt = 0;
    this.windowStart = now();
    this.windowBytes = 0;
    this.now = now;
    this.stopped = false;
    this.inflight = new Set();
    this.load = load || (async (url) => {
      const r = await client.fetch(url);
      const buf = await r.arrayBuffer();
      return buf.byteLength;
    });
  }

  /** Queue an object (higher priority first). */
  enqueue(bucket, key, { priority = 0, width, dpr, formats, estimatedBytes = 256 * 1024 } = {}) {
    this.queue.push({ bucket, key, priority, width, dpr, formats, estimatedBytes });
    this.queue.sort((a, b) => b.priority - a.priority);
    return this.pump();
  }

  cancel(bucket, key) {
    this.queue = this.queue.filter((i) => !(i.bucket === bucket && i.key === key));
  }

  /** Resolves once nothing is loading (queued items may remain). */
  async drain() {
    while (this.inflight.size) await Promise.all([...this.inflight]);
  }

  stop() {
    this.stopped = true;
    this.queue = [];
  }

  async refreshBudget() {
    if (this.budget && this.now() - this.budgetAt < (this.budget.ttlSeconds || 30) * 1000) return this.budget;
    try {
      this.budget = await this.client.prefetchBudget();
    } catch {
      this.budget = { bytesPerMinute: 0, concurrency: 0, ttlSeconds: 30 };
    }
    this.budgetAt = this.now();
    return this.budget;
  }

  /** Start as many queued items as the budget allows. */
  async pump() {
    if (this.stopped) return;
    const budget = await this.refreshBudget();
    if (this.now() - this.windowStart >= 60_000) {
      this.windowStart = this.now();
      this.windowBytes = 0;
    }
    const started = [];
    while (
      this.queue.length &&
      this.running < budget.concurrency &&
      this.windowBytes + this.queue[0].estimatedBytes <= budget.bytesPerMinute
    ) {
      const item = this.queue.shift();
      this.running++;
      this.windowBytes += item.estimatedBytes;
      const url = this.client.deliveryUrl(item.bucket, item.key, item);
      const task = this.load(url, item)
          .then((bytes) => {
            this.windowBytes += Math.max(0, bytes - item.estimatedBytes);
          })
          .catch(() => {})
          .finally(() => {
            this.running--;
            this.inflight.delete(task);
            this.pump();
          });
      this.inflight.add(task);
      started.push(task);
    }
    await Promise.all(started);
  }
}
