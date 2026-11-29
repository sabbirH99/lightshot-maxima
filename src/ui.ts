export const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

/** Resolves once what the page looks like now has been painted. The timeout covers a window that is
 * not being drawn (animation frames stop there). */
export const nextPaint = () =>
  new Promise<void>((resolve) => {
    let done = false;
    const finish = () => {
      if (!done) {
        done = true;
        resolve();
      }
    };
    requestAnimationFrame(() => requestAnimationFrame(finish));
    setTimeout(finish, 80);
  });
