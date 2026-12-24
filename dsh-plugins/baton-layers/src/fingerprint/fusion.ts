import type { FingerprintCandidate, FingerprintConfig } from '../types.ts'

export const RRF_K = 60.0
export const FUSION_KEYWORD_MIN_SCORE = 0.6

export function poolLimit(config: FingerprintConfig): number {
  if (!config.fusion) return config.max_candidates
  return Math.min(32, Math.max(12, config.max_candidates * 4))
}

interface Entry {
  candidate: FingerprintCandidate
  rankScore: number
  fromSemantic: boolean
  fromKeyword: boolean
}

/** Reciprocal Rank Fusion of semantic and keyword candidates. */
export function fuseCandidates(
  semantic: FingerprintCandidate[],
  keyword: FingerprintCandidate[],
  maxCandidates: number,
): FingerprintCandidate[] {
  if (maxCandidates === 0) return []
  const perChannelMax = 2.0 / (RRF_K + 1.0)
  const merged = new Map<string, Entry>()
  const add = (candidate: FingerprintCandidate, rank: number, fromSemantic: boolean): void => {
    const contribution = 1.0 / (RRF_K + rank + 1.0) / perChannelMax
    const existing = merged.get(candidate.kb_id)
    if (!existing) {
      merged.set(candidate.kb_id, {
        candidate: {
          ...candidate,
          matched_fields: [...candidate.matched_fields],
        },
        rankScore: contribution,
        fromSemantic,
        fromKeyword: !fromSemantic,
      })
      return
    }
    existing.rankScore += contribution
    if (fromSemantic) existing.fromSemantic = true
    else existing.fromKeyword = true
    if (!existing.candidate.material_version_id && candidate.material_version_id) {
      existing.candidate.material_version_id = candidate.material_version_id
    }
    if (!existing.candidate.kb_ref && candidate.kb_ref) {
      existing.candidate.kb_ref = candidate.kb_ref
    }
    for (const field of candidate.matched_fields) {
      if (!existing.candidate.matched_fields.includes(field)) {
        existing.candidate.matched_fields.push(field)
      }
    }
  }
  semantic.forEach((candidate, rank) => add(candidate, rank, true))
  keyword.forEach((candidate, rank) => add(candidate, rank, false))
  const out: FingerprintCandidate[] = []
  for (const entry of merged.values()) {
    entry.candidate.score = Math.min(1, entry.rankScore)
    if (entry.fromSemantic && entry.fromKeyword) {
      entry.candidate.matched_fields.push('hybrid:both')
    } else if (entry.fromKeyword) {
      entry.candidate.matched_fields.push('local-keyword')
    }
    out.push(entry.candidate)
  }
  out.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score
    return a.kb_id < b.kb_id ? -1 : a.kb_id > b.kb_id ? 1 : 0
  })
  return out.slice(0, maxCandidates)
}
