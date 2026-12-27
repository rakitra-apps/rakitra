/**
 * Calls `work` now and again `ms` after each time it ends, until the returned
 * function is called. A hidden page asks for nothing.
 */
export function poll(ms: number, work: () => Promise<unknown>): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let stopped = false;
  async function turn(first: boolean) {
    if (first || globalThis.document?.visibilityState !== 'hidden') {
      // A failure is for `work` to report; polling goes on.
      await work().catch(() => {});
    }
    if (!stopped) timer = setTimeout(() => void turn(false), ms);
  }
  void turn(true);
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}
