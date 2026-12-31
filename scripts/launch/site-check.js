// Accessibility (axe-core, WCAG 2.1 AA + best practice), horizontal-overflow and
// screenshot check for the staged site, at phone and desktop widths, light and dark.
//   npm install --prefix /tmp/axe axe-core@4 && NODE_PATH=/tmp/axe/node_modules:$(npm root -g) \
//     node scripts/launch/site-check.js "$PWD/docs/launch/site/index.html"
// Prints violations per viewport and every link on the page.

const { chromium } = require('playwright');
const fs = require('fs');
(async () => {
  const file = 'file://' + process.argv[2];
  const axe = fs.readFileSync(require.resolve('axe-core/axe.min.js'), 'utf8');
  const browser = await chromium.launch();
  const out = {};
  for (const [name, vp, scheme] of [['phone', {width: 375, height: 812}, 'light'], ['desktop', {width: 1280, height: 900}, 'light'], ['desktop-dark', {width: 1280, height: 900}, 'dark']]) {
    const page = await browser.newPage({ viewport: vp, colorScheme: scheme });
    await page.goto(file);
    await page.addScriptTag({ content: axe });
    const r = await page.evaluate(async () => await axe.run(document, { runOnly: ['wcag2a', 'wcag2aa', 'wcag21aa', 'best-practice'] }));
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
    await page.screenshot({ path: `${require('os').tmpdir()}/deacon-site-${name}.png`, fullPage: true });
    out[name] = { violations: r.violations.map(v => ({ id: v.id, impact: v.impact, nodes: v.nodes.length, sample: v.nodes[0] && v.nodes[0].target })), horizontalOverflow: overflow };
    if (name === 'desktop') out.links = await page.evaluate(() => [...document.querySelectorAll('a[href]')].map(a => a.getAttribute('href')));
    await page.close();
  }
  await browser.close();
  console.log(JSON.stringify(out, null, 1));
})();
