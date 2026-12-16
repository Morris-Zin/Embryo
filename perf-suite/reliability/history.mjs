import { gen, sample, regenerate } from "@anomaly/tear/pbt";
import assert from "node:assert/strict";

const [seed, count] = process.argv.slice(2).map(Number);
const basket = gen.record({
  branch: gen.int(1, 6),
  customer: gen.int(1, 200),
  items: gen.array(gen.record({ rank: gen.int(0, 149), qty: gen.int(1, 4) }),
    { minLength: 1, maxLength: 12 }),
  action: gen.int(0, 5),
});
for (const draw of sample(basket, {seed, count})) {
  assert.deepEqual(regenerate(basket, draw.token), draw.value);
  console.log(JSON.stringify(draw));
}
