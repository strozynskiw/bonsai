import { lookupUser, type User } from './data.ts';

export type Callback<T> = (err: Error | null, value?: T) => void;

export function getUser(id: number, cb: Callback<User>): void {
  lookupUser(id).then(
    (user) => cb(null, user),
    (err: unknown) => cb(err instanceof Error ? err : new Error(String(err))),
  );
}

export function getUsers(ids: number[], cb: Callback<User[]>): void {
  const users: User[] = new Array(ids.length);
  let pending = ids.length;
  if (pending === 0) {
    cb(null, []);
    return;
  }
  let failed = false;
  ids.forEach((id, index) => {
    getUser(id, (err, user) => {
      if (failed) {
        return;
      }
      if (err) {
        failed = true;
        cb(err);
        return;
      }
      users[index] = user as User;
      pending -= 1;
      if (pending === 0) {
        cb(null, users);
      }
    });
  });
}
