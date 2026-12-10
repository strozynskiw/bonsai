export class User {
  readonly id: number;
  displayName: string;
  email: string;

  constructor(id: number, displayName: string, email: string) {
    this.id = id;
    this.displayName = displayName;
    this.email = email;
  }

  /** @deprecated use displayName */
  get fullName(): string {
    return this.displayName;
  }

  /** @deprecated use displayName */
  set fullName(value: string) {
    this.displayName = value;
  }

  greet(): string {
    return `Hi, ${this.displayName}`;
  }
}
