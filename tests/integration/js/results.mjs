// With PARHELION_RESULTS set, appends a result to that file, for comparing runs.
import { appendFileSync } from "node:fs";

export function record(line) {
  const file = process.env.PARHELION_RESULTS;
  if (file) appendFileSync(file, `js ${line}\n`);
}
