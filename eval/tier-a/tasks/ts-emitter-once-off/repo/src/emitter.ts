export type Listener<T> = (payload: T) => void;

export class Emitter<T> {
  private listeners: Listener<T>[] = [];

  on(listener: Listener<T>): void {
    this.listeners.push(listener);
  }

  emit(payload: T): void {
    for (const listener of [...this.listeners]) {
      listener(payload);
    }
  }

  once(_listener: Listener<T>): void {
    throw new Error('not implemented');
  }

  off(_listener: Listener<T>): void {
    throw new Error('not implemented');
  }
}
