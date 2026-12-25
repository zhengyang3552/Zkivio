import { englishPlugins } from './en.js'

const $ = selector => document.querySelector(selector)
const search = $('#search')
const source = $('#source')
const categories = $('#categories')
const dialog = $('#detail')
const results = $('#results')
const content = $('#content')
const repo = 'https://github.com/kivio-app/kivio-plugins'
const labels = {
  'developer-tools': 'Developer tools', cloud: 'Cloud', productivity: 'Productivity',
  documents: 'Documents', media: 'Media', data: 'Data & files'
}
const english = () => document.documentElement.dataset.lang === 'en'
const t = (zh, en) => english() ? en : zh
const channel = p => p.channel === 'official' ? t('官方', 'Official') : t('社区', 'Community')
const copy = p => english() && englishPlugins[p.id]?.version === p.version ? englishPlugins[p.id] : p
const categoryName = c => english() ? labels[c.id] || c.name : c.name
let catalog
let category = ''
let phase = 'loading'
let shareTimer

function el(tag, className, text) {
  const node = document.createElement(tag)
  if (className) node.className = className
  if (text) node.textContent = text
  return node
}

function icon(id) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
  const use = document.createElementNS(svg.namespaceURI, 'use')
  use.setAttribute('href', '#' + id)
  svg.setAttribute('class', 'glyph')
  svg.setAttribute('aria-hidden', 'true')
  svg.append(use)
  return svg
}

function externalLink(url, label) {
  const a = el('a', '', label)
  a.href = url
  a.target = '_blank'
  a.rel = 'noopener noreferrer'
  a.append(icon('external'))
  return a
}

function identity(p, detail = false) {
  const row = el('div', 'identity')
  const logo = el('span', 'logo')
  const image = el('img')
  image.alt = ''
  if (!detail) image.loading = 'lazy'
  image.onerror = () => { logo.textContent = p.name.slice(0, 1) }
  image.src = p.icon
  logo.append(image)
  const info = el('div')
  const name = el('h2', '', copy(p).name)
  if (detail) name.id = 'plugin-title'
  info.append(name, el('small', '', [channel(p), 'v' + p.version].join(' · ')))
  row.append(logo, info)
  if (!detail) row.append(icon('arrow'))
  return row
}

function pluginURL(id) {
  const url = new URL(location.pathname, location.origin)
  url.searchParams.set('plugin', id)
  return url.href
}

function card(p) {
  const link = el('a', 'plugin')
  link.href = pluginURL(p.id)
  link.dataset.id = p.id
  link.setAttribute('aria-haspopup', 'dialog')
  link.append(identity(p), el('p', '', copy(p).summary))
  return link
}

function details(p) {
  const open = el('a', 'btn-pill btn-pill--signal', t('在 Kivio 中安装', 'Install in Kivio'))
  open.href = 'kivio://plugins/' + p.id
  open.append(icon('external'))
  const help = el('p', 'help')
  const download = el('a', '', t('下载 Kivio', 'Download Kivio'))
  download.href = '/#download'
  help.append(t('需支持网页唤起的桌面版。打开后选择设备并确认安装。', 'Requires a desktop build with link support. Choose a device and confirm in the app. '), download)
  open.addEventListener('click', () => {
    help.replaceChildren(t('未打开？请在桌面端「插件」中搜索 ', 'If the app didn’t open, search in Plugins for '),
      el('strong', '', copy(p).name), ' · ', download)
  })
  content.replaceChildren(identity(p, true), el('p', '', copy(p).summary), open, help)
  if (copy(p).inputHint) {
    content.append(el('h3', '', t('试着问 Kivio', 'Ask Kivio')), el('blockquote', '', copy(p).inputHint))
  }

  const meta = el('dl')
  function field(key, value) {
    if (!value) return
    const row = el('div')
    const dd = el('dd')
    dd.append(value)
    row.append(el('dt', '', key), dd)
    meta.append(row)
  }
  const component = { skills: 'Skills', mcpServers: 'MCP', agents: 'Agents', hooks: 'Hooks', commands: t('命令', 'Commands') }
  const dependency = { archive: t('上游文件', 'Upstream files'), binaries: t('可执行文件', 'Executables'), npm: 'npm' }
  field(t('分类', 'Category'), catalog.categories.filter(c => p.categoryIds.includes(c.id)).map(categoryName).join(' · '))
  field(t('组件', 'Components'), p.components.map(id => component[id] || id).join(' · '))
  field(t('额外下载', 'Downloads'), p.dependencies.map(id => dependency[id] || id).join(' · '))
  field(t('最低宿主版本', 'Requires'), 'Kivio ' + p.minHostVersion)
  field(t('作者', 'Author'), p.author)
  field(t('许可', 'License'), p.license)
  const path = p.bundled ? '/tree/' + catalog.commit + '/plugins/bundled/' + p.id
    : '/blob/' + catalog.commit + '/plugins/catalog.json'
  field(t('来源', 'Source'), externalLink(repo + path, p.bundled ? t('插件源码', 'Plugin source') : t('市场清单', 'Catalog entry')))
  if (/^[\w.-]+\/[\w.-]+$/.test(p.repository)) {
    field(t('上游仓库', 'Upstream'), externalLink('https://github.com/' + p.repository, p.repository))
  }
  content.append(meta, el('h3', '', t('版本记录', 'Version history')))
  for (const record of p.history) {
    const time = el('time', '', new Date(record.publishedAt).toLocaleDateString(document.documentElement.lang,
      { year: 'numeric', month: 'short', day: 'numeric' }))
    time.dateTime = record.publishedAt
    const release = el('div', 'release')
    release.append(el('span', '', 'v' + record.version), time,
      externalLink(repo + '/commit/' + record.commit, record.commit.slice(0, 7)))
    content.append(release)
  }
}

// Keep a shareable URL for the dialog. Returning to the list restores its existing filters and focus.
function renderDetail() {
  const id = new URLSearchParams(location.search).get('plugin')
  const title = t('插件市场 · Kivio', 'Plugin marketplace · Kivio')
  document.title = title
  if (!id || !catalog) {
    if (dialog.open) dialog.close()
    return
  }
  const plugin = catalog.plugins.find(p => p.id === id)
  if (plugin) {
    details(plugin)
    document.title = copy(plugin).name + ' · ' + title
  } else {
    const name = el('h2', '', t('找不到这个插件', 'Plugin not found'))
    name.id = 'plugin-title'
    content.replaceChildren(name, el('p', '', t('链接有误或插件已下架。关闭详情可查看当前目录。', 'The link is invalid or the plugin is no longer listed.')))
  }
  $('#share').hidden = !plugin
  $('#share span').textContent = t('复制链接', 'Copy link')
  $('#dismiss').setAttribute('aria-label', t('关闭详情', 'Close details'))
  if (!dialog.open) dialog.showModal()
  dialog.scrollTop = 0
}

function dismiss() {
  if (history.state?.fromList) history.back()
  else {
    history.replaceState(null, '', listURL())
    renderDetail()
  }
}

function listURL() {
  const params = new URLSearchParams()
  if (search.value.trim()) params.set('q', search.value.trim())
  if (category) params.set('category', category)
  if (source.value) params.set('source', source.value)
  return location.pathname + (params.toString() ? '?' + params : '')
}

function showMessage(text) {
  $('#message').hidden = !text
  $('#notice').textContent = text
  $('#retry').hidden = phase !== 'error'
}

function renderResults() {
  const terms = search.value.trim().toLowerCase().split(/\s+/).filter(Boolean)
  const filtered = catalog.plugins.filter(p => {
    if (source.value && p.channel !== source.value) return false
    if (category && !p.categoryIds.includes(category)) return false
    if (!terms.length) return true
    const en = englishPlugins[p.id]?.version === p.version ? englishPlugins[p.id] : null
    const haystack = [p.id, p.name, p.summary, p.author, p.repository, en?.name, en?.summary,
      ...p.components, ...catalog.categories.filter(c => p.categoryIds.includes(c.id)).flatMap(c => [c.name, labels[c.id]])].join(' ').toLowerCase()
    return terms.every(term => haystack.includes(term))
  })
  for (const button of categories.children) {
    button.setAttribute('aria-pressed', String(button.dataset.category === category))
  }
  const n = filtered.length
  $('#context').hidden = !terms.length && !category && !source.value
  $('#count').textContent = t(n + ' 个插件', n + (n === 1 ? ' plugin' : ' plugins'))
  if (source.value) $('#count').textContent += ' · ' + channel({ channel: source.value })
  const noCommunity = source.value === 'community' && !catalog.plugins.some(p => p.channel === 'community')
  showMessage(n ? '' : noCommunity
    ? t('首批社区插件正在征集中，欢迎提交你的作品。', 'Community submissions are open. Be the first to publish a plugin.')
    : t('没有匹配的插件，换个关键词或清除筛选试试。', 'No matching plugins. Try another keyword or clear the filters.'))
  results.replaceChildren(...filtered.map(card))
}

function renderList() {
  search.placeholder = t('搜索插件、工具或用途', 'Search plugins, tools or tasks')
  search.setAttribute('aria-label', t('搜索插件', 'Search plugins'))
  source.setAttribute('aria-label', t('按来源筛选', 'Filter by source'))
  categories.setAttribute('aria-label', t('按分类筛选', 'Filter by category'))
  if (!catalog) {
    showMessage(phase === 'error' ? t('暂时无法读取插件目录。', 'The catalog is unavailable right now.') : t('正在读取插件目录…', 'Loading plugins…'))
    return
  }
  const params = new URLSearchParams(location.search)
  search.value = (params.get('q') || '').slice(0, 96)
  source.replaceChildren(new Option(t('全部来源', 'All sources'), ''), new Option(t('官方', 'Official'), 'official'), new Option(t('社区', 'Community'), 'community'))
  source.value = ['official', 'community'].includes(params.get('source')) ? params.get('source') : ''
  category = catalog.categories.find(c => c.id === params.get('category'))?.id || ''
  const all = el('button', '', t('全部', 'All'))
  all.dataset.category = ''
  all.append(el('small', '', String(catalog.plugins.length)))
  categories.replaceChildren(all, ...catalog.categories.map(c => {
    const button = el('button', '', categoryName(c))
    button.dataset.category = c.id
    return button
  }))
  renderResults()
  const current = categories.querySelector('[aria-pressed=true]')
  if (current.offsetLeft + current.offsetWidth > categories.clientWidth) categories.scrollLeft = current.offsetLeft - categories.offsetLeft - 20
}

function updateList() {
  history.replaceState(null, '', listURL())
  renderResults()
}

results.addEventListener('click', event => {
  const link = event.target.closest('.plugin')
  if (!link || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.button) return
  event.preventDefault()
  history.pushState({ fromList: true }, '', link.href)
  renderDetail()
})
dialog.addEventListener('cancel', event => {
  event.preventDefault()
  dismiss()
})
dialog.addEventListener('click', event => {
  if (event.target !== dialog) return
  const box = dialog.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) dismiss()
})
$('#dismiss').onclick = dismiss
$('#share').onclick = async () => {
  const url = pluginURL(new URLSearchParams(location.search).get('plugin'))
  try {
    await navigator.clipboard.writeText(url)
    $('#share span').textContent = t('已复制', 'Copied')
    clearTimeout(shareTimer)
    shareTimer = setTimeout(() => { $('#share span').textContent = t('复制链接', 'Copy link') }, 1800)
  } catch {
    window.prompt(t('复制插件链接', 'Copy plugin link'), url)
  }
}
window.addEventListener('popstate', () => {
  renderDetail()
  if (!dialog.open && catalog && listURL() !== location.pathname + location.search) renderList()
})
search.oninput = source.onchange = updateList
categories.onclick = event => {
  const button = event.target.closest('button')
  if (!button) return
  category = button.dataset.category
  button.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  updateList()
}
$('[data-reset]').onclick = () => {
  search.value = source.value = category = ''
  updateList()
  categories.scrollLeft = 0
  search.focus({ preventScroll: true })
}
document.addEventListener('keydown', event => {
  if (event.key !== '/' || event.ctrlKey || event.metaKey || event.altKey || document.activeElement === search || dialog.open || search.disabled) return
  event.preventDefault()
  search.focus()
})
$('#language').onclick = () => {
  const lang = english() ? 'zh' : 'en'
  document.documentElement.lang = lang === 'zh' ? 'zh-CN' : 'en'
  document.documentElement.dataset.lang = lang
  try { localStorage.setItem('kivio-lang', lang) } catch {}
  renderList()
  renderDetail()
}

async function load() {
  phase = 'loading'
  renderList()
  renderDetail()
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), 15000)
  try {
    const response = await fetch('/plugin-market/v1/catalog.json', { signal: controller.signal, credentials: 'omit' })
    if (!response.ok) throw new Error('Catalog unavailable')
    const data = await response.json()
    if (!Array.isArray(data.categories) || !Array.isArray(data.plugins) || !data.plugins.length ||
      !data.plugins.every(p => /^[a-z0-9]+(-[a-z0-9]+)*$/.test(p.id) && p.id.length <= 64 &&
        /^\/plugin-market\/v1\/icons\/[a-f0-9]{64}\.(png|svg)$/.test(p.icon) && Array.isArray(p.history))) {
      throw new Error('Invalid catalog')
    }
    catalog = data
    for (const image of document.querySelectorAll('[data-logo]')) {
      const entry = data.plugins.find(p => p.id === image.dataset.logo)
      if (entry) image.setAttribute('href', entry.icon)
    }
    phase = 'ready'
    search.disabled = source.disabled = false
    renderList()
    renderDetail()
  } catch {
    catalog = undefined
    phase = 'error'
    search.disabled = source.disabled = true
    renderList()
  } finally {
    clearTimeout(timeout)
  }
}
$('#retry').onclick = load
load()
