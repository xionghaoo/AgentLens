const UNKNOWN_TOKEN_AMOUNT = '—';
const TOKEN_UNIT_YI = 100_000_000;
const TOKEN_UNIT_WAN = 10_000;
const TOKEN_SCALE_DECIMALS = 2;
const TOKEN_SCALE_FACTOR = 100;

interface TokenUnit {
  threshold: number;
  divisor: number;
  suffix: string;
}

const TOKEN_UNITS: readonly TokenUnit[] = [
  { threshold: TOKEN_UNIT_YI, divisor: TOKEN_UNIT_YI, suffix: '亿' },
  { threshold: TOKEN_UNIT_WAN, divisor: TOKEN_UNIT_WAN, suffix: '万' }
];

const zhIntegerFormatter = new Intl.NumberFormat('zh-CN', {
  maximumFractionDigits: 0
});

function isMissingTokenAmount(value: number | null | undefined): value is null | undefined {
  return value === null || value === undefined;
}

function isFiniteTokenAmount(value: number | null | undefined): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

function roundTokenAmount(value: number): number {
  return Math.round(value);
}

function formatGroupedInteger(value: number): string {
  return zhIntegerFormatter.format(value);
}

function trimTrailingZeros(fixedText: string): string {
  return fixedText.replace(/\.?0+$/, '');
}

function formatScaledCoefficient(hundredths: number): string {
  const sign = hundredths < 0 ? '-' : '';
  const absoluteHundredths = Math.abs(hundredths);
  const integerPart = Math.trunc(absoluteHundredths / TOKEN_SCALE_FACTOR);
  const fractionPart = absoluteHundredths % TOKEN_SCALE_FACTOR;
  const groupedInteger = formatGroupedInteger(integerPart);
  if (fractionPart === 0) {
    return `${sign}${groupedInteger}`;
  }
  const fractionText = trimTrailingZeros(String(fractionPart).padStart(TOKEN_SCALE_DECIMALS, '0'));
  return `${sign}${groupedInteger}.${fractionText}`;
}

function findHighestTokenUnitIndex(absoluteInteger: number): number {
  return TOKEN_UNITS.findIndex((unit) => absoluteInteger >= unit.threshold);
}

function shouldPromoteTokenUnit(hundredths: number, unitIndex: number): boolean {
  if (unitIndex <= 0) {
    return false;
  }
  const currentUnit = TOKEN_UNITS[unitIndex];
  const higherUnit = TOKEN_UNITS[unitIndex - 1];
  const promoteAt = (higherUnit.divisor / currentUnit.divisor) * TOKEN_SCALE_FACTOR;
  return hundredths >= promoteAt;
}

function computeScaledHundredths(absoluteInteger: number, divisor: number): number {
  return Math.round(absoluteInteger / (divisor / TOKEN_SCALE_FACTOR));
}

function formatScaledTokenAmount(absoluteInteger: number, unitIndex: number): string {
  const unit = TOKEN_UNITS[unitIndex];
  const hundredths = computeScaledHundredths(absoluteInteger, unit.divisor);
  if (shouldPromoteTokenUnit(hundredths, unitIndex)) {
    return formatScaledTokenAmount(absoluteInteger, unitIndex - 1);
  }
  return `${formatScaledCoefficient(hundredths)}${unit.suffix}`;
}

function formatAbsoluteTokenAmount(absoluteInteger: number): string {
  if (absoluteInteger < TOKEN_UNIT_WAN) {
    return formatGroupedInteger(absoluteInteger);
  }
  const unitIndex = findHighestTokenUnitIndex(absoluteInteger);
  return formatScaledTokenAmount(absoluteInteger, unitIndex);
}

export function formatTokenAmount(value: number | null | undefined): string {
  if (isMissingTokenAmount(value) || !isFiniteTokenAmount(value)) {
    return UNKNOWN_TOKEN_AMOUNT;
  }
  const rounded = roundTokenAmount(value);
  if (rounded === 0) {
    return '0';
  }
  const sign = rounded < 0 ? '-' : '';
  return `${sign}${formatAbsoluteTokenAmount(Math.abs(rounded))}`;
}

export function formatFullTokenAmount(value: number | null | undefined): string {
  if (isMissingTokenAmount(value) || !isFiniteTokenAmount(value)) {
    return UNKNOWN_TOKEN_AMOUNT;
  }
  return formatGroupedInteger(roundTokenAmount(value));
}
