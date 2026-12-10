export interface Task {
  name: string;
  run: () => Promise<string>;
}

/**
 * Run every task and return their results in the same order as the input.
 */
export async function runInOrder(tasks: Task[]): Promise<string[]> {
  const results: string[] = [];
  tasks.forEach(async (task) => {
    results.push(await task.run());
  });
  return results;
}
