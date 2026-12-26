import { getLocalTimezone } from './format';
import type { QueryFilter } from './types';

export function resolveFilterTimezone(filter?: QueryFilter | null): string {
  const requested = filter?.timezone?.trim();
  if (requested) {
    return requested;
  }
  return getLocalTimezone();
}

export function withQueryTimezone(filter: QueryFilter): QueryFilter {
  return {
    ...filter,
    timezone: resolveFilterTimezone(filter)
  };
}
