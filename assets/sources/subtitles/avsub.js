/* AVSub 的语言链接是带截断预览的详情页。完整文件由用户在网页上下载。 */
const SITE = 'https://www.avsubtitles.com'

async function page(source, path) {
  const url = SITE + path
  const html = await source.http.text(url, {mode: 'native'})
  if (/cf-chl-|challenge-platform|Just a moment\.\.\./i.test(html)) {
    throw Park.error('CONFIRM_REQUIRED', '站点验证暂未完成', {url})
  }
  return html
}

Park.register({
  key: 'avsub', name: 'AVSub', version: '0.1.0', apiVersion: 2,
  type: 'subtitle', homepage: SITE, domains: ['www.avsubtitles.com'],
  async search({keyword}) {
    const html = await page(this, '/search_results.php?search=' + encodeURIComponent(keyword))
    const movie = /href="(\/movie\d+\/[^/"?#]+)"/i.exec(html)
    if (!movie) return {items: [], partial: false}
    const detail = await page(this, movie[1])
    const items = []
    const seen = new Set()
    const link = /href="(\/movie\d+\/[^/"?#]+\/subtitles\/([a-z]{2})\/(\d+))"/gi
    let match
    while ((match = link.exec(detail))) {
      const [, path, language, id] = match
      if (!path.startsWith(movie[1] + '/') || seen.has(id)) continue
      seen.add(id)
      items.push({
        candidateId: id, name: '[' + language.toUpperCase() + '] ' + id + '.srt',
        language, action: 'openPage', page: SITE + path,
      })
    }
    return {items, partial: false}
  },
})
