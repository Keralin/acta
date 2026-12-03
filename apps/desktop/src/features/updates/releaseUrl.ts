/** Solo páginas de este repo: `https://github.com/edunavajas/acta/…`. */
export const ACTA_RELEASE_URL_PREFIX = "https://github.com/edunavajas/acta/";

export function isActaReleaseUrl(url: string): boolean {
  const u = url.trim();
  return u.startsWith(ACTA_RELEASE_URL_PREFIX) && !/\s/.test(u);
}

export const BREW_UPGRADE = "brew update && brew upgrade --cask acta";
