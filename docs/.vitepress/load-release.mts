/**
 * Build-time facts for the docs banner and the home-page counters.
 *
 * The latest release is loaded from public GitHub *web* URLs, not
 * api.github.com, so a shared-IP 403 rate limit on Actions cannot blank
 * the banner:
 *   1. HEAD/GET https://github.com/<repo>/releases/latest
 *      (302 to /releases/tag/<tag>)
 *   2. Fallback: https://github.com/<repo>/releases.atom
 *
 * Commit-since-previous counts and the home-page repo counters stay
 * best-effort via the public API when it is not rate-limited (or via
 * local git tags when present), and become null otherwise. This module
 * never reads GITHUB_TOKEN / GH_TOKEN.
 */
import { execFileSync } from 'node:child_process'

const REPO = 'BlitzkriegBot/BlitzkriegBot'
const GH = `https://github.com/${REPO}`
const API = 'https://api.github.com'

export type ReleaseBanner = {
  /** Tag without a single leading "v", for display. */
  version: string
  tag: string
  url: string
  /** Commits on the latest release since the previous stable release. */
  changes: number | null
}

export type RepoCounts = {
  /** Commits reachable from the default branch (main). */
  commits: number | null
  /** Merged pull requests in the repository. */
  pullRequests: number | null
}

type GhRelease = {
  tag_name?: string
  html_url?: string
  published_at?: string
  draft?: boolean
  prerelease?: boolean
}

type PublicRelease = {
  tag: string
  url: string
}

const UA = {
  'User-Agent': 'BlitzkriegBot-docs',
} as const

async function getJson(path: string): Promise<{ ok: boolean; status: number; json: unknown; headers: Headers }> {
  const res = await fetch(`${API}${path}`, {
    headers: {
      ...UA,
      Accept: 'application/vnd.github+json',
      'X-GitHub-Api-Version': '2022-11-28',
    },
    signal: AbortSignal.timeout(8000),
  })
  const json = res.ok ? await res.json() : null
  return { ok: res.ok, status: res.status, json, headers: res.headers }
}

function displayVersion(tag: string): string {
  return tag.startsWith('v') ? tag.slice(1) : tag
}

function tagFromReleaseUrl(url: string): string | null {
  const m = url.match(/\/releases\/tag\/([^/?#]+)/)
  if (!m) return null
  try {
    return decodeURIComponent(m[1])
  } catch {
    return m[1]
  }
}

function looksPrerelease(tag: string): boolean {
  return /(?:^|[-.])(rc|alpha|beta|pre|preview|dev|snapshot)(?:[-.]|\d|$)/i.test(tag)
}

function releaseUrl(tag: string): string {
  return `${GH}/releases/tag/${encodeURIComponent(tag)}`
}

/** Resolve the latest stable tag from the public /releases/latest redirect. */
async function latestFromRedirect(): Promise<PublicRelease | null> {
  const latestUrl = `${GH}/releases/latest`
  const headers = { ...UA, Accept: 'text/html' }

  for (const method of ['HEAD', 'GET'] as const) {
    try {
      const res = await fetch(latestUrl, {
        method,
        redirect: 'manual',
        headers,
        signal: AbortSignal.timeout(8000),
      })
      const loc = res.headers.get('location')
      if (loc) {
        const abs = new URL(loc, latestUrl).toString()
        const tag = tagFromReleaseUrl(abs)
        if (tag) return { tag, url: releaseUrl(tag) }
      }
      const tag = tagFromReleaseUrl(res.url)
      if (tag) return { tag, url: releaseUrl(tag) }
    } catch {
      /* try next method / follow fallback */
    }
  }

  try {
    const res = await fetch(latestUrl, {
      method: 'GET',
      redirect: 'follow',
      headers,
      signal: AbortSignal.timeout(8000),
    })
    const tag = tagFromReleaseUrl(res.url)
    if (tag) return { tag, url: releaseUrl(tag) }
  } catch {
    /* atom fallback in the caller */
  }
  return null
}

function parseReleasesAtom(xml: string): PublicRelease[] {
  const out: PublicRelease[] = []
  const seen = new Set<string>()
  const hrefRe = /<link[^>]*href="(https:\/\/github\.com\/[^"]+\/releases\/tag\/[^"]+)"/g
  for (const m of xml.matchAll(hrefRe)) {
    const raw = m[1].replace(/&amp;/g, '&').split('?')[0]
    const tag = tagFromReleaseUrl(raw)
    if (!tag || seen.has(tag)) continue
    seen.add(tag)
    out.push({ tag, url: releaseUrl(tag) })
  }
  return out
}

async function releasesFromAtom(): Promise<PublicRelease[]> {
  try {
    const res = await fetch(`${GH}/releases.atom`, {
      headers: { ...UA, Accept: 'application/atom+xml, application/xml, text/xml' },
      signal: AbortSignal.timeout(8000),
    })
    if (!res.ok) return []
    return parseReleasesAtom(await res.text())
  } catch {
    return []
  }
}

async function previousStableFromApi(latestTag: string): Promise<string | null> {
  try {
    const { ok, json } = await getJson(`/repos/${REPO}/releases?per_page=10`)
    if (!ok || !Array.isArray(json)) return null
    const stable = (json as GhRelease[])
      .filter((r) => r && !r.draft && !r.prerelease && r.tag_name)
      .map((r) => r.tag_name as string)
      .filter((t) => t !== latestTag)
    return stable[0] ?? null
  } catch {
    return null
  }
}

function previousStableFromLocalGit(latestTag: string): string | null {
  try {
    const out = execFileSync(
      'git',
      ['tag', '--list', 'v*', '--sort=-v:refname'],
      { encoding: 'utf8', timeout: 5000, stdio: ['ignore', 'pipe', 'ignore'] },
    )
    for (const raw of out.split(/\r?\n/)) {
      const tag = raw.trim()
      if (!tag || tag === latestTag || looksPrerelease(tag)) continue
      return tag
    }
  } catch {
    /* not a git checkout, or tags were not fetched */
  }
  return null
}

async function previousStableTag(latestTag: string, atom: PublicRelease[]): Promise<string | null> {
  const fromAtom = atom.map((r) => r.tag).filter((t) => t !== latestTag && !looksPrerelease(t))
  if (fromAtom[0]) return fromAtom[0]
  const fromApi = await previousStableFromApi(latestTag)
  if (fromApi) return fromApi
  return previousStableFromLocalGit(latestTag)
}

function countFromLocalGit(previousTag: string, latestTag: string): number | null {
  try {
    const out = execFileSync(
      'git',
      ['rev-list', '--count', `${previousTag}..${latestTag}`],
      { encoding: 'utf8', timeout: 5000, stdio: ['ignore', 'pipe', 'ignore'] },
    ).trim()
    const n = Number(out)
    return Number.isFinite(n) && n >= 0 ? n : null
  } catch {
    return null
  }
}

async function changesSincePrevious(latestTag: string, previousTag: string | null): Promise<number | null> {
  if (!previousTag) return null
  try {
    const cmp = await getJson(
      `/repos/${REPO}/compare/${encodeURIComponent(previousTag)}...${encodeURIComponent(latestTag)}`,
    )
    const ahead = cmp.ok && cmp.json && typeof cmp.json === 'object'
      ? (cmp.json as { ahead_by?: unknown }).ahead_by
      : null
    if (typeof ahead === 'number' && ahead >= 0) return ahead
  } catch {
    /* fall through to local git */
  }
  return countFromLocalGit(previousTag, latestTag)
}

async function commitCount(): Promise<number | null> {
  const res = await fetch(`${API}/repos/${REPO}/commits?sha=main&per_page=1`, {
    headers: {
      ...UA,
      Accept: 'application/vnd.github+json',
      'X-GitHub-Api-Version': '2022-11-28',
    },
    signal: AbortSignal.timeout(8000),
  })
  if (!res.ok) return null
  const link = res.headers.get('link') ?? ''
  const last = link.match(/[?&]page=(\d+)>;\s*rel="last"/)
  if (!last) return null
  const n = Number(last[1])
  return Number.isFinite(n) && n > 0 ? n : null
}

async function mergedPullRequests(): Promise<number | null> {
  const q = encodeURIComponent(`repo:${REPO} is:pr is:merged`)
  const { ok, json } = await getJson(`/search/issues?q=${q}&per_page=1`)
  if (!ok || !json || typeof json !== 'object') return null
  const total = (json as { total_count?: unknown }).total_count
  return typeof total === 'number' && total >= 0 ? total : null
}

export async function loadRepoCounts(): Promise<RepoCounts> {
  try {
    const [commits, pullRequests] = await Promise.all([commitCount(), mergedPullRequests()])
    return { commits, pullRequests }
  } catch {
    return { commits: null, pullRequests: null }
  }
}

export async function loadReleaseBanner(): Promise<ReleaseBanner | null> {
  try {
    const atom = await releasesFromAtom()
    const latest = (await latestFromRedirect()) ?? atom.find((r) => !looksPrerelease(r.tag)) ?? atom[0] ?? null
    if (!latest?.tag) return null
    const previous = await previousStableTag(latest.tag, atom)
    const changes = await changesSincePrevious(latest.tag, previous)
    return {
      version: displayVersion(latest.tag),
      tag: latest.tag,
      url: latest.url,
      changes,
    }
  } catch {
    return null
  }
}
