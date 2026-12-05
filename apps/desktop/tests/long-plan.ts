/** A plan of `steps` steps, each a heading, a link, a list, a table and a code block. */
export const planText = (steps: number) =>
  Array.from(
    { length: steps },
    (_, index) => `## Step ${index + 1}

Update [the implementation](src/step-${index}.ts) and validate the result.

- Keep input responsive during background work.
- Preserve document state when switching threads.

| Check | Result |
| --- | --- |
| Input | Immediate |
| Backend | Pending |

\`\`\`text
step-${index}
\`\`\`
`,
  ).join('\n');

export const longPlanText = planText(80);
