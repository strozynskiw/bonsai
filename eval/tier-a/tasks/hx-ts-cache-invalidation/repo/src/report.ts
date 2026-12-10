import type { UserDirectory } from './api.ts';
import type { User } from './store.ts';

/** One display line for a user. */
export function formatUser(user: User): string {
  return `${user.name} <${user.email}> (${user.team})`;
}

export interface TeamSummary {
  team: string;
  members: string[];
}

/**
 * Group the current users by team. This always reads through ``list()`` so a
 * summary never shows a stale roster.
 */
export function teamSummary(directory: UserDirectory): TeamSummary[] {
  const groups = new Map<string, string[]>();
  for (const user of directory.list()) {
    const members = groups.get(user.team) ?? [];
    members.push(user.name);
    groups.set(user.team, members);
  }
  return [...groups.entries()]
    .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
    .map(([team, members]) => ({ team, members: [...members].sort() }));
}
