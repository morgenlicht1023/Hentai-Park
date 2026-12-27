/* 字幕猫：GET /index.php?search={词} 的结果页列出详情页（/subs/{编号}/{别名}.html），详情页里的下载锚点指向同站的 SRT。
   只展开前三个详情页；下载地址留在脚本内存，宿主用候选 ID 取描述符。 */
const SITE = 'https://www.subtitlecat.com'
const SEARCH = SITE + '/index.php?search='
// 详情页上限与并发数：结果页按相关度排列，靠前的详情已经覆盖主要版本。
const PAGE_LIMIT = 3
const CONCURRENCY = 2
const DETAIL = /^\/subs\/\d+\/([^/]+)\.html$/
const FILE = /^\/subs\/\d+\/[^/]+\.srt$/
// 语言码：两到三个字母，可带地区或数字区号（zh-CN、es-419）。
const LANGUAGE = /^[A-Za-z]{2,3}(?:-[A-Za-z]{2,4}|-[0-9]{3})?$/
// 详情页标题「{别名} subtitles – 100+ languages (SRT) | Subtitle Cat」（旧版没有中间一段）：别名就是版本。
// 别名恒在「subtitles –」之前，其后到结尾都是站点附加的信息，竖线有几条、中间换行都一并剥掉；要求以 Subtitle Cat 结尾，免得误剥别的标题。
const TITLE = /\s+subtitles\s+–[\s\S]*Subtitle Cat\s*$/i
// 验证页标题：去掉首尾空白后整体等于，与运行时 challengePage 识别的两个标题一致。
const CHALLENGE_TITLE = /^(?:Just a moment(?:\.{3}|…)?|Attention Required!?\s*\|\s*Cloudflare)$/i
// 挑战页标记：Cloudflare 给元素起的名字。
const CHALLENGE_ELEMENTS = '[id^="cf-chl-"], [class*="cf-chl-"], .cf-turnstile, input[name="cf-turnstile-response"], iframe[src^="https://challenges.cloudflare.com/"]'
const downloads = new Map()

// 页面里指向本站的链接：按页面地址展开、去重，只留路径匹配的；坏地址直接跳过。
function links(doc, page, pattern) {
  const found = new Map()
  for (const a of doc.querySelectorAll('a[href]')) {
    let url
    try { url = new URL(a.getAttribute('href'), page) } catch (_) { continue }
    if (url.origin === SITE && pattern.test(url.pathname) && !found.has(url.href)) found.set(url.href, [url, a])
  }
  return found
}

// 拦截页（Cloudflare 挑战页或访问被拒的提示页）没有结果，只在页面没有结果链接时判断：标题是验证页标题且没有站点内容
// （结果页的标题是「{搜索词} subtitles – Subtitle Cat」，以这些词开头的搜索词不能中招），或者页面带挑战标记。
// 标记按标签和脚本内容找：搜索词回显在标题或输入框的值里碰不到。
function intercepted(doc, content) {
  if (CHALLENGE_TITLE.test((doc.querySelector('title')?.textContent ?? '').trim())) return !content
  return doc.querySelector(CHALLENGE_ELEMENTS) !== null ||
    [...doc.querySelectorAll('script')].some(s => /_cf_chl_opt\s*=/.test(s.textContent ?? ''))
}

// 语言码：优先锚点 id="download_{码}"，其次文件名去掉详情别名（不含 .html）后的后缀。
function language(a, file, stem) {
  const id = a.getAttribute('id')
  const code = id?.startsWith('download_') ? id.slice(9) : file.startsWith(stem + '-') ? file.slice(stem.length + 1, -4) : ''
  return LANGUAGE.test(code) ? code : undefined
}

// 文件名里的百分号编码解不开时保留原样。
function decoded(file) {
  try { return decodeURIComponent(file) } catch (_) { return file }
}

Park.register({
  key: 'subtitlecat', name: '字幕猫', version: '0.1.2', apiVersion: 2,
  type: 'subtitle', homepage: SITE, domains: ['www.subtitlecat.com'],
  // 与站点脚本同一约定：search(request) 收 {keyword}。固定用原生请求：字幕通道没有浏览器可回退。
  async search({keyword}) {
    // 先清上一轮：搜索页失败时，上一轮的候选不再能取到下载地址。
    downloads.clear()
    // 查询词按搜索表单的提交方式编码：空格是加号。
    const page = SEARCH + encodeURIComponent(keyword).replace(/%20/g, '+')
    const doc = Park.html.parse(await this.http.text(page, {mode: 'native'}))
    const pages = [...links(doc, page, DETAIL).keys()].slice(0, PAGE_LIMIT)
    const form = doc.querySelector('input[name="search"]') !== null
    if (!pages.length && intercepted(doc, form)) throw Park.error('CONFIRM_REQUIRED', '站点验证暂未完成', {url: page})
    // 既没有详情链接也没有搜索框：页面结构变了，不能当作空结果。
    if (!pages.length && !form) throw new Error('invalid_response')
    // 两路并发按顺序取详情页，结果按下标归位：展示顺序不受返回先后影响。
    const queue = pages.map((href, index) => [href, index])
    const results = new Array(pages.length)
    const worker = async () => {
      while (queue.length) {
        const [href, index] = queue.shift()
        try {
          results[index] = await this.readDetail(href, index, keyword)
        } catch (err) {
          results[index] = {error: err}
        }
      }
    }
    await Promise.all(Array.from({length: CONCURRENCY}, worker))
    const items = []
    let failed = 0
    for (const result of results) result.items ? items.push(...result.items) : failed++
    // 详情全部失效是来源错误：沿用首个失败的分类，失效的详情不重试。
    if (pages.length && failed === pages.length) {
      const {error} = results[0]
      throw Park.error(error.code || 'PARSE', '字幕详情页读取失败', {
        url: pages[0], status: error.status, diagnostics: error.diagnostics,
      })
    }
    return {items, partial: failed > 0}
  },

  // 一页详情：版本取页面标题，候选取指向本站的 SRT 链接。
  async readDetail(page, index, keyword) {
    const doc = Park.html.parse(await this.http.text(page, {mode: 'native'}))
    const files = links(doc, page, FILE)
    const section = doc.querySelector('h2.sec-title') !== null
    if (!files.size && intercepted(doc, section)) throw Park.error('CONFIRM_REQUIRED', '站点验证暂未完成', {url: page})
    // 既没有下载链接也没有小节标题：页面结构变了，算这一页失效；有标题没链接是空页。
    if (!files.size && !section) throw new Error('invalid_response')
    const stem = DETAIL.exec(new URL(page).pathname)[1].replace(/\.html$/, '')
    // 别名就是搜索词时不带版本，免得每条候选重复一遍。
    const alias = (doc.querySelector('title')?.textContent ?? '').replace(TITLE, '').trim()
    const edition = alias.toLowerCase() === keyword.toLowerCase() ? '' : alias
    const items = []
    for (const [href, [url, a]] of files) {
      const file = url.pathname.slice(url.pathname.lastIndexOf('/') + 1)
      const candidateId = index + ':' + items.length
      const code = language(a, file, stem)
      downloads.set(candidateId, {url: href, formatHint: 'srt'})
      items.push({
        candidateId, name: decoded(file), action: 'load', formatHint: 'srt',
        ...(edition ? {edition} : {}), ...(code ? {language: code} : {}),
      })
    }
    return {items}
  },

  download(candidateId) { return downloads.get(candidateId) },
})
