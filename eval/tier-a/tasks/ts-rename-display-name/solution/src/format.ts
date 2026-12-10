import type { User } from './user.ts';

export function label(user: User): string {
  return `${user.displayName} <${user.email}>`;
}

export function initials(user: User): string {
  return user.displayName
    .split(' ')
    .map((word) => word.charAt(0))
    .join('')
    .toUpperCase();
}
