/* Javrate 列表与搜索数据源；播放地址由站点播放器页签名生成，播放交给应用内网页。 */
Park.register({
  i18n: {
    'zh-Hant': {
      '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放': '成人影片，支援最新、熱門、中文字幕、分類、搜尋與網頁播放', '国产AV': '國產AV', '有码': '有碼', '无码': '無碼',
      '推荐影片': '推薦影片', '你可能也喜欢': '你可能也喜歡',
      '搜索番号、作品名或女优': '搜尋番號、作品名或女優', '站点返回 HTTP {status}': '站點返回 HTTP {status}', '页面不存在': '頁面不存在', '作品不存在': '作品不存在',
    },
    ja: {
      '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放': '成人動画。新着、人気、中文字幕、カテゴリ、検索、ウェブ再生に対応', '国产AV': '中国製AV', '有码': 'モザイクあり', '无码': 'モザイクなし',
      '推荐影片': 'おすすめ作品', '你可能也喜欢': 'あなたへのおすすめ',
      '搜索番号、作品名或女优': '品番・作品名・女優で検索', '站点返回 HTTP {status}': 'サイトが HTTP {status} を返しました', '页面不存在': 'ページが見つかりません', '作品不存在': '作品が見つかりません',
    },
    ko: {
      '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放': '성인 영화. 최신, 인기, 중국어 자막, 분류, 검색, 웹 재생 지원', '国产AV': '중국산 AV', '有码': '모자이크 있음', '无码': '모자이크 없음',
      '推荐影片': '추천 작품', '你可能也喜欢': '마음에 들 만한 작품',
      '搜索番号、作品名或女优': '품번, 작품명 또는 배우 검색', '站点返回 HTTP {status}': '사이트가 HTTP {status}을(를) 반환함', '页面不存在': '페이지가 존재하지 않습니다', '作品不存在': '작품이 존재하지 않습니다',
    },
    en: {
      '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放': 'Adult videos with latest, trending, Chinese subtitles, categories, search and web playback', '国产AV': 'Chinese AV', '有码': 'Censored', '无码': 'Uncensored',
      '推荐影片': 'Recommended', '你可能也喜欢': 'You may also like',
      '搜索番号、作品名或女优': 'Search by code, title or actress', '站点返回 HTTP {status}': 'Site returned HTTP {status}', '页面不存在': 'Page not found', '作品不存在': 'Work not found',
    },
    es: {
      '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放': 'Vídeos para adultos: novedades, tendencias, subtítulos en chino, categorías, búsqueda y reproducción web', '国产AV': 'AV chino', '有码': 'Con censura', '无码': 'Sin censura',
      '推荐影片': 'Recomendados', '你可能也喜欢': 'También te puede gustar',
      '搜索番号、作品名或女优': 'Buscar por código, título o actriz', '站点返回 HTTP {status}': 'El sitio devolvió HTTP {status}', '页面不存在': 'Página no encontrada', '作品不存在': 'Obra no encontrada',
    },
    ru: {
      '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放': 'Видео для взрослых: новинки, популярное, китайские субтитры, категории, поиск и воспроизведение в веб-плеере', '国产AV': 'Китайское AV', '有码': 'С цензурой', '无码': 'Без цензуры',
      '推荐影片': 'Рекомендуем', '你可能也喜欢': 'Вам также может понравиться',
      '搜索番号、作品名或女优': 'Поиск по коду, названию или актрисе', '站点返回 HTTP {status}': 'Сайт вернул HTTP {status}', '页面不存在': 'Страница не найдена', '作品不存在': 'Произведение не найдено',
    },
    ar: {
      '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放': 'فيديوهات للبالغين مع الأحدث والرائج والترجمة الصينية والتصنيفات والبحث والتشغيل عبر الويب', '国产AV': 'AV صيني', '有码': 'مع تنقيح', '无码': 'بدون تنقيح',
      '推荐影片': 'أعمال موصى بها', '你可能也喜欢': 'قد يعجبك أيضاً',
      '搜索番号、作品名或女优': 'ابحث بالرمز أو اسم العمل أو الممثلة', '站点返回 HTTP {status}': 'أعاد الموقع HTTP {status}', '页面不存在': 'الصفحة غير موجودة', '作品不存在': 'العمل غير موجود',
    },
  },
  key: 'javrate', name: 'Javrate', version: '0.0.1', minAppVersion: '0.13.6', type: 'video', category: 'jav',
  color: '#A78BFA', description: '成人影片，支持最新、热门、中文字幕、分类、搜索与网页播放',
  homepage: 'https://www.javrate.com', domains: ['javrate.com'], language: 'zh-Hant',
  network: {mode: 'auto', vpnHint: true},
  imageHeaders: {Referer: 'https://www.javrate.com/'},
  linkPatterns: ['javrate\\.com/movie/detail/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\\.html)?(?:[/?#]|$)'],
  idPattern: '^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$', idExample: '5a7898fd-cdd3-40cd-926c-d5f1427ddcef',
  defaultFeed: 'new',
  feeds: [{key: 'new', label: '最近更新'}, {key: 'best', label: '本周热门'}, {key: 'subtitle', label: '中文字幕'}, {key: 'censored', label: '有码'},
    {key: 'uncensored', label: '无码'}, {key: 'chinese', label: '国产AV'}, {key: 'demosaic', label: '无码破解'}],
  searchHint: '搜索番号、作品名或女优',
  BASE: 'https://www.javrate.com',
  // 列表分页地址为「路径-排序-页码」，热门榜为 ?page=页码；字幕与破解列表的卡片不一定带标记，由列表标题补充。
  FEEDS: {new: {path: '/movie/new/2-2-'}, best: {path: '/best/thisweek?page='}, subtitle: {path: '/movie/subtitle/1-2-', marked: '中文字幕'},
    censored: {path: '/menu/censored/5-2-'}, uncensored: {path: '/menu/uncensored/5-2-'}, chinese: {path: '/menu/chinese/5-2-'},
    demosaic: {path: '/movie/demosaic/1-2-', marked: '无码破解'}},
  // 详情页关联分组的站点标题与对应文案。
  SECTIONS: {'推荐影片': '推荐影片', '你可能也喜歡': '你可能也喜欢'},
  ID: /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/,
  LINK: /^\/movie\/detail\/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.html(?:[?#]|$)/i,

  text(node) { return node ? Park.html.text(node) : ''; },

  clean(value) { return String(value || '').replace(/\s+/g, ' ').trim(); },

  categoryOf(text) {
    if (/有[碼码]/.test(text)) return '有码';
    if (/無[碼码]/.test(text)) return '无码';
    if (/國[產产]/.test(text)) return '国产AV';
    return '';
  },

  editions(text) {
    const list = [];
    // 「無碼·中字」是同时带破解与字幕两个标记的卡片。
    if (/無碼破解|无码破解|無碼·中字/.test(text)) list.push('无码破解');
    if (/中文字幕|中英字幕|無碼·中字/.test(text)) list.push('中文字幕');
    return list;
  },

  cover(value) {
    if (!value || /^data:/i.test(value)) return '';
    try {
      // 封面主机可能更换，只校验公网 HTTPS。
      const u = new URL(String(value).trim(), this.BASE);
      const safe = Park.url.parse(u.href, this.BASE, [u.hostname]);
      return safe ? safe.href : '';
    } catch (_) { return ''; }
  },

  isoSeconds(value) {
    const m = /^PT(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?$/.exec(String(value || ''));
    return m ? Number(m[1] || 0) * 3600 + Number(m[2] || 0) * 60 + Number(m[3] || 0) : undefined;
  },

  validId(id) {
    const value = String(id ?? '').trim().toLowerCase();
    if (!this.ID.test(value)) throw Park.error('NOT_FOUND', '作品编号无效');
    return value;
  },

  async getPage(path) {
    const response = await this.http.get(this.BASE + path, {document: true});
    if (response.status === 404) throw Park.error('NOT_FOUND', '页面不存在');
    if (!response.ok) throw Park.error('HTTP', '站点返回 HTTP {status}', {params: {status: response.status}, status: response.status});
    if (response.body.length > 4 * 1024 * 1024) throw Park.error('PARSE', '影片页面过大');
    return Park.html.parse(response.body);
  },

  cards(doc, marked) {
    const items = [];
    for (const a of doc.querySelectorAll('a.movie-card-link[href]')) {
      const match = this.LINK.exec(a.getAttribute('href') || '');
      // 封面与标题各有一个链接；个别卡片的 data-movie-id 与链接不一致，以详情链接为准。
      if (!match || items.some(item => item.id === match[1].toLowerCase())) continue;
      const card = a.closest('.mgn-item, .mg-item') || a;
      const img = a.querySelector('img') || card.querySelector('img');
      const badge = this.text(card.querySelector('.mgn-badges, .mg-corner--tr'));
      const date = this.clean(this.text(card.querySelector('.mgn-date')));
      const code = this.clean(a.getAttribute('data-movie-code'));
      items.push({
        id: match[1].toLowerCase(), title: this.clean(a.getAttribute('title')) || this.text(card.querySelector('h3') || a),
        cover: this.cover(img && img.getAttribute('src')), workCode: code || undefined,
        category: this.categoryOf(this.text(card.querySelector('.mgn-badge-type'))), badge, coverAspect: 16 / 9,
        // 最新列表的卡片只写「昨日」这类相对时间，不换算成日期。
        uploaded: /^\d{4}-\d{2}-\d{2}$/.test(date) ? date : undefined,
        authors: [...card.querySelectorAll('.mgn-actress a[title]')].map(node => this.clean(node.getAttribute('title'))).filter(Boolean),
        editions: [...new Set([...this.editions(badge), ...(marked ? [marked] : [])])],
      });
    }
    return items;
  },

  async listing(url, req, marked) {
    const page = Math.max(1, Math.floor(Number(req.page) || 1));
    const doc = await this.getPage(url(page));
    const info = Park.html.attr(doc.querySelector('.pagination-wrapper[data-page-info]'), 'data-page-info');
    const totalPages = Math.max(page, Number((/共\s*(\d+)\s*頁/.exec(info) || [])[1]) || page);
    return {items: this.cards(doc, marked), page, totalPages, hasNext: page < totalPages};
  },

  async feed(key, req) {
    const feed = this.FEEDS[key];
    if (!feed) throw Park.error('CONFIG', '未知列表');
    return this.listing(page => feed.path + page, req, feed.marked);
  },

  async search(req) {
    const keyword = this.clean(req.keyword);
    if (!keyword) return {items: [], page: 1, totalPages: 1, hasNext: false};
    // 沿用站点搜索页分页控件给出的地址形式。
    const base = '/search/' + encodeURIComponent('A片') + '/' + encodeURIComponent(keyword) + '/?tab=movie&category=0&sort=1&page=';
    return this.listing(page => base + page, req);
  },

  async detail(id) {
    id = this.validId(id);
    const doc = await this.getPage('/movie/detail/' + id + '.html');
    const title = this.text(doc.querySelector('h1'));
    if (!title) throw Park.error('NOT_FOUND', '作品不存在');
    let data = {};
    for (const node of doc.querySelectorAll('script[type="application/ld+json"]')) {
      try { data = JSON.parse(node.textContent || ''); } catch (_) { continue; }
      if (data['@type'] === 'VideoObject') break;
    }
    const poster = doc.querySelector('img.player-skeleton-cover');
    const actress = [...new Set([...doc.querySelectorAll('a.actress-swiper-link[data-actress-name]')].map(node => this.clean(node.getAttribute('data-actress-name'))).filter(Boolean))];
    const maker = this.clean(doc.querySelector('.issuer-link')?.getAttribute('data-issuer-name'));
    const score = Number((/評分\s*([\d.]+)/.exec(Park.html.attr(doc.querySelector('.movie-score-badge'), 'aria-label')) || [])[1]);
    const tags = [...new Set([...doc.querySelectorAll('a[data-category-name="movie_category_list"][href^="/keywords/movie/"][title]')]
      .map(node => this.clean(node.getAttribute('title'))).filter(Boolean))];
    const relatedSections = [];
    let heading = '';
    // 关联分组的标题是紧挨卡片网格之前的 h2；出演女优的其他作品是横向滑动组件，不是卡片网格。
    for (const node of doc.querySelectorAll('h2, .mgn-grid')) {
      if (!node.querySelector('.mgn-item')) { heading = this.text(node); continue; }
      const section = this.SECTIONS[heading];
      const group = section ? this.cards(node).filter(item => item.id !== id) : [];
      if (group.length) relatedSections.push({title: section, items: group});
    }
    return {
      id, title, url: this.BASE + '/movie/detail/' + id + '.html', cover: this.cover(Park.html.attr(poster, 'src') || data.thumbnailUrl),
      workCode: this.clean(data.identifier?.value) || undefined, uploaded: String(data.uploadDate || '').slice(0, 10), description: this.clean(data.description),
      category: this.categoryOf(this.text(doc.querySelector('a.movie-type-link'))), authors: actress,
      editions: this.editions(this.text(doc.querySelector('.movie-update-strip')) + ' ' + title), rating: score || undefined,
      views: Number(data.interactionStatistic?.userInteractionCount) || undefined, duration: this.isoSeconds(data.duration),
      tags: [
        ...(tags.length ? [{namespace: 'tag', label: '标签', tags: tags.map(name => ({name, keyword: name}))}] : []),
        ...(actress.length ? [{namespace: 'artist', label: '演员', tags: actress.map(name => ({name, keyword: name}))}] : []),
        ...(maker ? [{namespace: 'group', label: '制作商', tags: [{name: maker, keyword: maker}]}] : []),
      ],
      relatedSections: relatedSections.length ? relatedSections : undefined,
    };
  },

  // 播放器页 /player/v2 由详情页 iframe 提供，签名播放地址只在网页内有效，不在插件里解析。
  async webVideo(id) {
    id = this.validId(id);
    const doc = await this.getPage('/movie/detail/' + id + '.html');
    const u = Park.url.site(this, Park.html.attr(doc.querySelector('iframe#v2-player'), 'src'), this.BASE);
    if (!u || u.origin !== this.BASE || u.pathname !== '/player/v2' || !u.searchParams.get('payload')) throw Park.error('NOT_FOUND', '作品不存在');
    return {url: u.href, frameDomains: []};
  },
});
