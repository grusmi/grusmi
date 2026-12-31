export const clamp = (value, low = 0, high = 1) => Math.min(high, Math.max(low, value));
export const mix = (from, to, amount) => from + (to - from) * amount;
export const part = (value, start, end) => clamp((value - start) / (end - start));
export const smooth = (value) => value * value * value * (value * (value * 6 - 15) + 10);
export const settle = (value) => 1 - (1 - value) ** 4;

export const gapBetween = (one, other) => Math.max(other.left - one.right, one.left - other.right, other.top - one.bottom, one.top - other.bottom);

const CLEARANCE = 5;
const BARELY_THERE = 0.1;
export const visibilityOver = (box, texts) => texts.reduce((least, text) => Math.min(least, 1 - clamp(text.opacity / BARELY_THERE) * (1 - smooth(clamp(gapBetween(box, text) / CLEARANCE)))), 1);

export const bend = (from, to, first, second, amount) => {
  const rest = 1 - amount;
  const [a, b, c, d] = [rest ** 3, 3 * rest ** 2 * amount, 3 * rest * amount ** 2, amount ** 3];
  return { x: from.x * a + first.x * b + second.x * c + to.x * d, y: from.y * a + first.y * b + second.y * c + to.y * d };
};
