const { test, expect } = require('@playwright/test');
const http = require('node:http');
const page_ = `<!doctype html><title>Words</title><button onclick="this.textContent='clicked'">go</button>`;
test('a page served in the box', async ({ page }) => {
  const server = http.createServer((q, r) => { r.setHeader('content-type','text/html'); r.end(page_); });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  await page.getByRole('button', { name: 'go' }).click();
  await expect(page.getByRole('button')).toHaveText('clicked');
  expect((await page.getByRole('button').boundingBox()).width).toBeGreaterThan(20);
  await page.screenshot({ path: '/tmp/shot.png' });
  server.close();
});
