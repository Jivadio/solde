// SPDX-License-Identifier: AGPL-3.0-or-later
// "Connect a bank", in two steps: the bank first, then its own flow. The
// list is every connector the server offers; what happens once one is picked
// belongs to that connector's declared setup flow (`connectors/registry.ts`),
// so one bank's sign-in can change without touching another's. The details
// are sent once, sealed by the server and never shown again.
import { useQuery } from '@tanstack/react-query';
import { createElement, useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { Connector } from '../api/client';
import { connectorsQuery } from '../api/queries';
import { Button } from '../components/Button';
import { Dialog, DialogFooter } from '../components/Dialog';
import { Badge, Notice } from '../components/Display';
import { Icon } from '../components/Icon';
import { connectionFlow } from '../connectors/registry';
import { ErrorState, LoadingState } from './common';

export function AddConnectionDialog({
  open,
  onClose,
  initialConnectorId,
  onConnected,
}: {
  open: boolean;
  onClose: () => void;
  /** Open straight on this connector's flow (a banner's "set it up"). */
  initialConnectorId?: string;
  /** The new connection: start its first sync. */
  onConnected: (connectionId: string) => Promise<unknown>;
}) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title={t('connections.add.title')}
      description={t('connections.add.intro')}
    >
      <AddConnectionBody
        initialConnectorId={initialConnectorId}
        busy={busy}
        onBusy={setBusy}
        onClose={onClose}
        onConnected={onConnected}
      />
    </Dialog>
  );
}

interface FormProps {
  onBusy: (busy: boolean) => void;
  onClose: () => void;
  onConnected: (connectionId: string) => Promise<unknown>;
}

function AddConnectionBody({
  initialConnectorId,
  busy,
  ...props
}: FormProps & { initialConnectorId?: string; busy: boolean }) {
  const { t } = useTranslation();
  const connectors = useQuery(connectorsQuery);
  // The first step is the bank list; the second one is the chosen bank's flow.
  const [chosenId, setChosenId] = useState<string | null>(
    initialConnectorId ?? null,
  );
  const panel = useRef<HTMLDivElement>(null);
  // The dialog places focus once, when it opens. Each step change unmounts
  // the focused control, so move focus ourselves: into the flow's first field
  // when a bank is chosen, back to the list when it is left.
  const inFlow = useRef(false);
  useEffect(() => {
    const node = panel.current;
    if (!node) return;
    if (chosenId) {
      node
        .querySelector<HTMLElement>(
          'input:not([type="hidden"]):not([disabled]), select:not([disabled]), textarea:not([disabled])',
        )
        ?.focus();
    } else if (inFlow.current) {
      node.querySelector<HTMLElement>('.sd-choice')?.focus();
    }
    inFlow.current = chosenId !== null;
  }, [chosenId, connectors.data]);

  if (connectors.isPending) {
    return (
      <div className="sd-dialog__body">
        <LoadingState />
      </div>
    );
  }
  if (connectors.isError) {
    return (
      <div className="sd-dialog__body">
        <ErrorState
          error={connectors.error}
          onRetry={() => void connectors.refetch()}
        />
      </div>
    );
  }

  const chosen = connectors.data.find((connector) => connector.id === chosenId);
  const Flow = chosen ? connectionFlow(chosen.setup_flow) : undefined;
  return (
    <div ref={panel}>
      {chosen ? (
        <div className="sd-dialog__body sd-form">
          <div className="sd-row">
            <span className="label">{chosen.display_name}</span>
            <Button
              variant="ghost"
              size="sm"
              disabled={busy}
              onClick={() => setChosenId(null)}
            >
              {t('connections.add.back')}
            </Button>
          </div>
          {chosen.stability === 'experimental' && (
            <p className="caption sd-muted">
              {t('connections.add.experimental')}
            </p>
          )}
          {Flow ? (
            // The flow comes from a static registry, not from the server.
            createElement(Flow, { key: chosen.id, connector: chosen, ...props })
          ) : (
            <>
              <Notice tone="negative">{t('connections.add.noFlow')}</Notice>
              <DialogFooter>
                <Button variant="ghost" onClick={props.onClose}>
                  {t('common.cancel')}
                </Button>
              </DialogFooter>
            </>
          )}
        </div>
      ) : (
        <BankChoice
          connectors={connectors.data}
          onChoose={setChosenId}
          onClose={props.onClose}
        />
      )}
    </div>
  );
}

/** Step one: which bank. One click enters that connector's setup flow. */
function BankChoice({
  connectors,
  onChoose,
  onClose,
}: {
  connectors: Connector[];
  onChoose: (connectorId: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const id = useId();

  if (connectors.length === 0) {
    return (
      <div className="sd-dialog__body sd-form">
        <Notice tone="info">{t('connections.add.noConnectors')}</Notice>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            {t('common.cancel')}
          </Button>
        </DialogFooter>
      </div>
    );
  }

  return (
    <div className="sd-dialog__body sd-form">
      <ul className="sd-choices" aria-label={t('connections.add.chooseBank')}>
        {connectors.map((connector) => {
          const experimental = connector.stability === 'experimental';
          const badgeId = `${id}-${connector.id}-stability`;
          return (
            <li key={connector.id}>
              <button
                type="button"
                className="sd-choice"
                aria-label={connector.display_name}
                aria-describedby={experimental ? badgeId : undefined}
                onClick={() => onChoose(connector.id)}
              >
                <span className="sd-choice__body">
                  <span className="sd-choice__name">
                    {connector.display_name}
                  </span>
                  {experimental && (
                    <Badge tone="warning">
                      <span id={badgeId}>
                        {t('connections.add.experimentalBadge')}
                      </span>
                    </Badge>
                  )}
                </span>
                <Icon name="chevron-right" size={18} />
              </button>
            </li>
          );
        })}
      </ul>
      <DialogFooter>
        <Button variant="ghost" onClick={onClose}>
          {t('common.cancel')}
        </Button>
      </DialogFooter>
    </div>
  );
}
