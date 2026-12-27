/* 迅雷字幕：按关键词查询，只接受清单内 HTTPS 地址上的 SRT/VTT/ASS/SSA。
   下载地址留在脚本内存，宿主用候选 ID 取描述符。 */
const SEARCH = 'https://api-shoulei-ssl.xunlei.com/oracle/subtitle?name='
// 与清单的 downloadHosts 相同：其他主机上的链接直接丢弃，不成为候选。
const DOWNLOAD = 'https://subtitle.v.geilijiasu.com/'
const downloads = new Map()
// 字段缺省或为 null 不算异常（名称缺省时用文件名）；有值但类型不对才算。
const mistyped = (value, check) => value != null && !check(value)
Park.register({
  key: 'xunlei', name: '迅雷', version: '0.1.2', apiVersion: 2,
  type: 'subtitle', homepage: 'https://api-shoulei-ssl.xunlei.com',
  domains: ['api-shoulei-ssl.xunlei.com'],
  // 与站点脚本同一约定：search(request) 收 {keyword}。运行时会把 search 的首个参数规范成请求对象，
  // 直接传字符串到不了脚本。
  async search({keyword}) {
    // 先清掉上一轮候选：搜索页被拦截或结构异常时下面会抛错，旧候选不能再下载。
    downloads.clear()
    // 固定用原生请求：默认模式遇到 403、429 或连接失败会改走浏览器，而字幕通道没有浏览器。
    const rows = JSON.parse(await this.http.text(SEARCH + encodeURIComponent(keyword), {mode: 'native'})).data
    if (!Array.isArray(rows)) throw new Error('invalid_response')
    const items = []
    for (const row of rows) {
      if (typeof row?.url !== 'string' || !row.url.startsWith(DOWNLOAD)) continue
      // 单条字段类型不对只丢这一条，不让整次搜索失败。
      if (mistyped(row.name, v => typeof v === 'string') || mistyped(row.languages, Array.isArray)) continue
      // 运行时不自带 URL：文件名直接从路径尾部取，脚本不依赖平台的 polyfill 包。
      const file = row.url.split(/[?#]/)[0].split('/').pop()
      if (!/\.(vtt|srt|ass|ssa)$/i.test(file)) continue
      const candidateId = String(items.length)
      const formatHint = file.split('.').pop().toLowerCase()
      downloads.set(candidateId, {url: row.url, formatHint})
      items.push({
        candidateId, name: row.name || file, action: 'load', formatHint,
        ...(row.languages?.length ? {language: row.languages.join('/')} : {}),
      })
    }
    return {items, partial: false}
  },
  download(candidateId) { return downloads.get(candidateId) },
})
