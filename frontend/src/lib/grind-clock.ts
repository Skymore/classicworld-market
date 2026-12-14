/** "3:05" or "42s". */
export const buffClock = (seconds: number) =>
  seconds >= 60 ? `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, "0")}` : `${Math.ceil(seconds)}s`;
