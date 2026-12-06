import { defineConfig } from 'vitepress'

export default defineConfig({
  title: 'CloudBuild',
  description: 'Fast, flexible, observable builds in Rust',
  cleanUrls: true,
  themeConfig: {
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
