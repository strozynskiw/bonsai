export type Listener<T> = (payload: T) => void;

interface Registration<T> {
  fn: Listener<T>;
  once: boolean;
}

export class Emitter<T> {
  private listeners: Registration<T>[] = [];

  on(listener: Listener<T>): void {
    this.listeners.push({ fn: listener, once: false });
  }

  once(listener: Listener<T>): void {
    this.listeners.push({ fn: listener, once: true });
  }

  off(listener: Listener<T>): void {
    for (let i = this.listeners.length - 1; i >= 0; i--) {
      if (this.listeners[i].fn === listener) {
        this.listeners.splice(i, 1);
        return;
      }
    }
  }

  emit(payload: T): void {
    for (const registration of [...this.listeners]) {
      if (registration.once) {
        const index = this.listeners.indexOf(registration);
        if (index !== -1) {
          this.listeners.splice(index, 1);
        }
      }
      registration.fn(payload);
    }
  }
}
