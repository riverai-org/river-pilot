import { appendFileSync, readFileSync } from 'node:fs';

export function recordDesktopTest(receipt, spec) {
  appendFileSync(receipt, `${JSON.stringify(spec)}\n`);
}

export function requireDesktopTests(receipt, spec) {
  let contents;
  try {
    contents = readFileSync(receipt, 'utf8');
  } catch (cause) {
    throw new Error(`Desktop scenario ${spec} has no executed-test receipt: ${receipt}`, {
      cause,
    });
  }
  const entries = contents.trim().split('\n').filter(Boolean);
  if (entries.length === 0) {
    throw new Error(`Desktop scenario ${spec} executed no passing tests: ${receipt}`);
  }
  for (const entry of entries) {
    if (JSON.parse(entry) !== spec) {
      throw new Error(`Desktop scenario ${spec} has a receipt for another spec: ${receipt}`);
    }
  }
  return entries.length;
}
