// Reduced motion makes a floor ride one synchronous scroll and a channel tune one synchronous
// swap, so a key that leaked shows at once.
export const SYNC_MOTION = { reducedMotion: 'reduce' } as const;

// WCAG 2.2's SC 2.2.2 asks for a way to stop motion that "starts automatically" and "lasts more
// than five seconds" (https://www.w3.org/TR/WCAG22/#pause-stop-hide).
export const MOTION_LIMIT_S = 5;
