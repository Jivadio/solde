// SPDX-License-Identifier: AGPL-3.0-or-later
// The contract every connector's connection flow implements: the dialog owns
// the frame (title, closing, busy state), the flow owns the steps.
import type { Connector } from '../api/client';

/**
 * What the add-connection dialog hands a flow. A flow renders its own form,
 * composes the shared fields (or a component of its own) and calls back once
 * the connection exists.
 */
export interface ConnectionFlowProps {
  /** The connector chosen in the dialog. */
  connector: Connector;
  /** Tell the dialog a request is running, so it cannot be closed. */
  onBusy: (busy: boolean) => void;
  /** Close the dialog: the flow, and any secret it held, is dropped. */
  onClose: () => void;
  /**
   * The new connection: start its first sync. A flow that keeps the dialog
   * open (to answer a security check there) awaits it and shows its failure
   * inside the dialog; the others call it and close.
   */
  onConnected: (connectionId: string) => Promise<unknown>;
}
