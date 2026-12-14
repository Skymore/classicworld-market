// Deadlines follow the capture clock, independent of how long OCR takes.
// Accept the closest half-period early so a little jitter at 10 fps does
// not turn a 100 ms interval into a dropped frame and a 200 ms gap.
export function frameSampler(every) {
  let next, last;
  return (ts) => {
    if (last === undefined || ts < last || ts >= next + every) {
      // First frame, clock reset (new share source), or a long pause.
      // Rebase instead of trying to catch up with a burst of frames.
      next = ts;
    } else if (ts < next - every / 2 || ts - last < every / 2) {
      return false;
    }
    last = ts;
    next += every;
    return true;
  };
}
