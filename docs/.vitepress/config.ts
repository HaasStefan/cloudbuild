import { defineConfig } from 'vitepress'

export default defineConfig({
  title: 'CloudBuild',
  description: 'Fast, flexible, observable builds in Rust',
  cleanUrls: true,
  lastUpdated: true,
  head: [
    ['link', { rel: 'icon', type: 'image/png', href: '/cloudbuild-mark.png' }],
    ['meta', { name: 'theme-color', content: '#041713' }]
  ],
  themeConfig: {
    logo: '/cloudbuild-mark.png',
    nav: [
      { text: 'Guide', link: '/guide/quick-start' },
      { text: 'Architecture', link: '/architecture' },
      { text: 'GitHub', link: 'https://github.com/HaasStefan/cloudbuild' }
    ],
    sidebar: [
      {
        text: 'Guide',
        items: [
          { text: 'Quick start', link: '/guide/quick-start' },
          { text: 'Manifest', link: '/guide/manifest' },
          { text: 'Custom resolvers', link: '/guide/resolvers' },
          { text: 'Remote cache', link: '/guide/cache' },
          { text: 'File tracing', link: '/guide/tracing' },
          { text: 'Hermetic builds', link: '/guide/hermetic' },
          { text: 'Resources and priority', link: '/guide/resources' },
          { text: 'Distributed CI', link: '/guide/distributed' },
          { text: 'VS Code', link: '/guide/vscode' },
          { text: 'Performance', link: '/guide/performance' }
        ]
      },
      {
        text: 'Reference',
        items: [
          { text: 'Architecture', link: '/architecture' },
          { text: 'JSON schema', link: '/schema' },
          { text: 'CLI', link: '/cli' }
        ]
      }
    ],
    search: { provider: 'local' }
  }
})
