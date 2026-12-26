import React from 'react';
import { formatFullTokenAmount, formatTokenAmount } from '../../shared/formatTokenAmount';

const UNKNOWN_TOKEN_AMOUNT = '—';

export { formatTokenAmount };

export interface TokenAmountProps {
  value: number | null | undefined;
}

function buildTokenAmountLabel(fullText: string): string {
  if (fullText === UNKNOWN_TOKEN_AMOUNT) {
    return 'Token 数量未知';
  }
  return `${fullText} Token`;
}

export function TokenAmount({ value }: TokenAmountProps): React.JSX.Element {
  const compactText = formatTokenAmount(value);
  const fullText = formatFullTokenAmount(value);
  const accessibleLabel = buildTokenAmountLabel(fullText);
  return (
    <span
      className="token-amount"
      tabIndex={0}
      title={fullText}
      aria-label={accessibleLabel}
    >
      <span className="token-amount-value" aria-hidden="true">
        {compactText}
      </span>
    </span>
  );
}
