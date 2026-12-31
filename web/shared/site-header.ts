import logo from '../../images/logo.svg';
import { siteHelp, type Product } from './site-help';

export type { Product };

const githubIcon =
  '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M12 .5C5.65.5.5 5.65.5 12c0 5.08 3.29 9.39 7.86 10.91.58.11.79-.25.79-.56 0-.27-.01-1.18-.02-2.14-3.2.7-3.87-1.36-3.87-1.36-.52-1.33-1.28-1.69-1.28-1.69-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.77 2.7 1.26 3.36.96.1-.75.4-1.26.73-1.55-2.55-.29-5.24-1.28-5.24-5.69 0-1.26.45-2.29 1.19-3.09-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.17 1.18a11.02 11.02 0 0 1 5.77 0c2.2-1.49 3.17-1.18 3.17-1.18.63 1.59.23 2.76.11 3.05.74.8 1.19 1.83 1.19 3.09 0 4.42-2.69 5.39-5.26 5.68.41.36.78 1.06.78 2.14 0 1.54-.01 2.79-.01 3.17 0 .31.21.67.8.56A11.51 11.51 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5Z"/></svg>';

export function siteHeader(product: Product, extraActions = '') {
  return `<header class="site-header">
    <div class="brand"><a class="brand-home" href="${import.meta.env.BASE_URL}"><img src="${logo}" alt="" /><span>ristretto</span></a><span class="brand-divider" aria-hidden="true">/</span><select id="product" class="product-picker" aria-label="Switch playground"><option value="playground" ${product === 'playground' ? 'selected' : ''}>playground</option><option value="jshell" ${product === 'jshell' ? 'selected' : ''}>jshell</option><option value="desktop" ${product === 'desktop' ? 'selected' : ''}>desktop</option><option value="doom" ${product === 'doom' ? 'selected' : ''}>doom</option></select></div>
    <p class="local-note"><span>Your code stays on your device.</span></p>
    <div class="header-actions"><a class="github-link" href="https://github.com/theseus-rs/ristretto" target="_blank" rel="noreferrer" aria-label="View on GitHub" title="View on GitHub">${githubIcon}</a><button id="theme" class="theme-toggle" type="button" aria-label="Color theme"></button>${extraActions}${siteHelp(product)}</div>
  </header>`;
}

export function initializeSiteHeader() {
  const product = document.querySelector<HTMLSelectElement>('#product')!;
  product.addEventListener('change', () => {
    location.assign(`${import.meta.env.BASE_URL}${product.value}/`);
  });
  const help = document.querySelector<HTMLDetailsElement>('.header-help')!;
  const helpToggle = help.querySelector('summary')!;
  const closeHelp = () => {
    help.open = false;
    helpToggle.focus();
  };
  help.querySelector<HTMLButtonElement>('#close-help')!.addEventListener('click', closeHelp);
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && help.open) {
      event.preventDefault();
      closeHelp();
    }
  });
  document.addEventListener('pointerdown', (event) => {
    if (event.target instanceof Node && !help.contains(event.target)) help.open = false;
  });
}
