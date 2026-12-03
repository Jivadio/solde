// SPDX-License-Identifier: AGPL-3.0-or-later
// A stand-in for the browser's `EventSource` (jsdom has none): tests push
// server-sent events into the streams the app opened.
import { vi } from 'vitest';
import type { SyncEvent } from '../api/client';

type Listener = (event: MessageEvent<string>) => void;

export class FakeEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: FakeEventSource[] = [];

  readonly url: string;
  readyState = FakeEventSource.OPEN;
  onerror: ((event: Event) => void) | null = null;
  private readonly listeners = new Map<string, Listener[]>();

  constructor(url: string) {
    this.url = url;
    FakeEventSource.instances.push(this);
  }

  addEventListener(name: string, listener: Listener) {
    this.listeners.set(name, [...(this.listeners.get(name) ?? []), listener]);
  }

  close() {
    this.readyState = FakeEventSource.CLOSED;
  }

  /** Delivers one event, named after its `type` like the server does. */
  emit(event: SyncEvent) {
    const message = new MessageEvent('message', {
      data: JSON.stringify(event),
    });
    for (const listener of this.listeners.get(event.type) ?? []) {
      listener(message);
    }
  }
}

/** Installs the fake and returns a way to reach the open stream. */
export function installFakeEventSource() {
  FakeEventSource.instances = [];
  vi.stubGlobal('EventSource', FakeEventSource);
  return {
    /** The latest stream the app opened and did not close. */
    current: () => {
      const open = FakeEventSource.instances.filter(
        (s) => s.readyState !== FakeEventSource.CLOSED,
      );
      const last = open.at(-1);
      if (!last) throw new Error('no open event stream');
      return last;
    },
  };
}
