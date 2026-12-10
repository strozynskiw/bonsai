import { User } from './user.ts';

const rows = new Map<number, User>();

export function save(user: User): void {
  rows.set(user.id, user);
}

export function find(id: number): User | undefined {
  return rows.get(id);
}

export function displayNameFor(id: number): string {
  const user = rows.get(id);
  return user ? user.displayName : '(unknown)';
}

export function clear(): void {
  rows.clear();
}
