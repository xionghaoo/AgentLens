import React from 'react';
import { formatFullTokenAmount, formatTokenAmount } from '../../shared/formatTokenAmount';

const UNKNOWN_TOKEN_AMOUNT = '—';
const TOKEN_AMOUNT_STYLE_ID = 'token-amount-styles';

const TOKEN_AMOUNT_CSS = `
.token-amount {
  position: relative;
  display: inline-block;
  max-width: 100%;
  vertical-align: baseline;
  cursor: default;
  outline: none;
  border-radius: 2px;
}
.token-amount:focus-visible {
  outline: 2px solid currentColor;
  outline-offset: 2px;
}
.token-amount-value {
  white-space: nowrap;
}
.token-amount-tooltip {
  position: absolute;
  left: 50%;
  bottom: calc(100% + 6px);
  z-index: 30;
  transform: translateX(-50%);
  padding: 4px 8px;
  border-radius: 4px;
  background: #1f2937;
  color: #f9fafb;
  font-size: 12px;
  line-height: 1.4;
  white-space: nowrap;
  pointer-events: none;
  visibility: hidden;
  opacity: 0;
  box-shadow: 0 4px 12px rgba(15, 23, 42, 0.18);
}
.token-amount:hover .token-amount-tooltip,
.token-amount:focus-visible .token-amount-tooltip {
  visibility: visible;
  opacity: 1;
}
`;

export { formatTokenAmount };

export interface TokenAmountProps {
  value: number | null | undefined;
}

function ensureTokenAmountStyles(): void {
  if (typeof document === 'undefined') {
    return;
  }
  if (document.getElementById(TOKEN_AMOUNT_STYLE_ID) !== null) {
    return;
  }
  const styleElement = document.createElement('style');
  styleElement.id = TOKEN_AMOUNT_STYLE_ID;
  styleElement.textContent = TOKEN_AMOUNT_CSS;
  document.head.appendChild(styleElement);
}

function buildTokenAmountLabel(fullText: string): string {
  if (fullText === UNKNOWN_TOKEN_AMOUNT) {
    return 'Token 数量未知';
  }
  return `${fullText} Token`;
}

export function TokenAmount({ value }: TokenAmountProps): React.JSX.Element {
  ensureTokenAmountStyles();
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
      <span className="token-amount-tooltip" role="tooltip" aria-hidden="true">
        {fullText}
      </span>
    </span>
  );
}
