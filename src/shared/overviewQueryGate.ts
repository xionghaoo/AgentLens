export interface LatestRequestGate {
  next: () => number;
  isCurrent: (requestSeq: number) => boolean;
  current: () => number;
}

export function createLatestRequestGate(): LatestRequestGate {
  let currentSeq = 0;
  return {
    next: () => {
      currentSeq += 1;
      return currentSeq;
    },
    isCurrent: (requestSeq: number) => requestSeq === currentSeq,
    current: () => currentSeq
  };
}

export function shouldDisplayQueryResult(requestSeq: number, latestSeq: number): boolean {
  return requestSeq === latestSeq;
}

export function pickLatestFilter<T>(filtersInOrder: T[]): T | null {
  if (filtersInOrder.length === 0) {
    return null;
  }
  return filtersInOrder[filtersInOrder.length - 1] ?? null;
}
