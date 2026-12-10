export interface User {
  id: string;
  name: string;
  email: string;
  team: string;
}

function compareUsers(left: User, right: User): number {
  if (left.name !== right.name) {
    return left.name < right.name ? -1 : 1;
  }
  if (left.id !== right.id) {
    return left.id < right.id ? -1 : 1;
  }
  return 0;
}

/** The source of truth: an in-memory table of users. */
export class UserStore {
  private readonly users: Map<string, User> = new Map();

  insert(user: User): User {
    if (this.users.has(user.id)) {
      throw new Error(`duplicate user: ${user.id}`);
    }
    const stored = { ...user };
    this.users.set(user.id, stored);
    return { ...stored };
  }

  find(id: string): User | undefined {
    const user = this.users.get(id);
    return user === undefined ? undefined : { ...user };
  }

  findByEmail(email: string): User | undefined {
    for (const user of this.users.values()) {
      if (user.email === email) {
        return { ...user };
      }
    }
    return undefined;
  }

  all(): User[] {
    return [...this.users.values()].map((user) => ({ ...user })).sort(compareUsers);
  }

  update(id: string, changes: Partial<Omit<User, 'id'>>): User {
    const current = this.users.get(id);
    if (current === undefined) {
      throw new Error(`unknown user: ${id}`);
    }
    const updated = { ...current, ...changes };
    this.users.set(id, updated);
    return { ...updated };
  }

  remove(id: string): boolean {
    return this.users.delete(id);
  }

  size(): number {
    return this.users.size;
  }
}
