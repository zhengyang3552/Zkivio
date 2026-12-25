// Use these translations only when the signed catalog lists the same version.
export const englishPlugins = {
  'feishu-cli': {
    version: '1.0.0',
    name: 'Feishu CLI',
    summary: 'Manage messages, documents, spreadsheets, calendars, and tasks in Feishu.',
    inputHint: 'What’s on my Feishu calendar today?'
  },
  'wecom-cli': {
    version: '1.0.0',
    name: 'WeCom CLI',
    summary: 'Manage chats, mail, docs, sheets, calendars, meetings, tasks, and WeDrive with the official WeCom CLI.',
    inputHint: 'Show me my WeCom schedule for today.'
  },
  'github': {
    version: '1.1.0',
    name: 'GitHub',
    summary: 'Review pull requests, issues, and Actions runs with GitHub’s Skills, CLI, and local or remote MCP server.',
    inputHint: 'Find pull requests awaiting review and failed CI runs in this repository.'
  },
  'stitch': {
    version: '1.1.0',
    name: 'Google Stitch',
    summary: 'Design and build interfaces with 16 Google Labs Skills. Online work requires Stitch MCP.',
    inputHint: 'Design a personal portfolio homepage in Stitch using a light theme.'
  },
  'gitlab': {
    version: '1.0.0',
    name: 'GitLab',
    summary: 'Manage merge requests, issues, and CI/CD with glab, including on self-hosted GitLab instances.',
    inputHint: 'Find out why the pipeline failed in this GitLab project.'
  },
  'aliyun': {
    version: '1.0.0',
    name: 'Alibaba Cloud CLI',
    summary: 'Inspect resources and make explicitly approved changes. Set your region and RAM permissions first.',
    inputHint: 'List the ECS instances in this region and flag any unusual statuses.'
  },
  'docker': {
    version: '1.0.0',
    name: 'Docker',
    summary: 'Inspect containers, images, and Compose projects. Requires access to Docker Engine.',
    inputHint: 'Which containers in this Compose project are unhealthy?'
  },
  'kubernetes': {
    version: '1.0.0',
    name: 'Kubernetes',
    summary: 'Diagnose workloads and rollouts with kubectl. Requires a configured cluster and the right RBAC permissions.',
    inputHint: 'Find out why pods in this namespace won’t start.'
  },
  'helm': {
    version: '1.0.0',
    name: 'Helm',
    summary: 'Render and review Helm charts locally or deploy them to a Kubernetes cluster.',
    inputHint: 'Review the manifests rendered from this Helm chart.'
  },
  'terraform': {
    version: '1.0.0',
    name: 'Terraform',
    summary: 'Review infrastructure code and plans. Applying changes requires cloud credentials and explicit approval.',
    inputHint: 'Check this Terraform plan for unexpected deletions.'
  },
  'aws': {
    version: '1.0.0',
    name: 'AWS CLI',
    summary: 'Inspect AWS resources and CloudWatch logs. Requires a profile, a region, and IAM permissions.',
    inputHint: 'Check instance health in this AWS region and find unusual log entries.'
  },
  'azure': {
    version: '1.0.0',
    name: 'Azure CLI',
    summary: 'Inspect resource groups, resources, and deployments. Sign in to a tenant with access to the subscription.',
    inputHint: 'Show me the resource groups in this Azure subscription.'
  },
  'digitalocean': {
    version: '1.0.0',
    name: 'DigitalOcean',
    summary: 'Inspect Droplets, apps, and clusters with doctl. Requires DigitalOcean API access.',
    inputHint: 'Check the status of my DigitalOcean Droplets.'
  },
  'vercel': {
    version: '1.0.0',
    name: 'Vercel',
    summary: 'Inspect projects, preview deployments, and build logs with a Vercel account that has project access.',
    inputHint: 'Why did my latest Vercel preview deployment fail?'
  },
  'netlify': {
    version: '1.0.0',
    name: 'Netlify',
    summary: 'Check Netlify sites, builds, and draft deploys. Requires an account with access to the site.',
    inputHint: 'Review this Netlify site’s configuration and prepare a draft deploy.'
  },
  'cloudflare': {
    version: '1.1.0',
    name: 'Cloudflare',
    summary: 'Use Cloudflare’s official Skills and remote MCP server. Includes Wrangler and the Cloudflare CLI.',
    inputHint: 'Show me the deployment settings for this Cloudflare Workers project.'
  },
  'supabase': {
    version: '1.1.0',
    name: 'Supabase',
    summary: 'Manage databases, migrations, Auth, and Edge Functions with Supabase Skills, remote MCP, and the CLI.',
    inputHint: 'Review the migrations and database policies in this Supabase project.'
  },
  'firebase': {
    version: '1.0.0',
    name: 'Firebase',
    summary: 'Check Firebase projects, emulators, and Hosting. Requires Google project access.',
    inputHint: 'Review my Firebase Hosting configuration and prepare a preview channel.'
  },
  'sentry': {
    version: '1.1.0',
    name: 'Sentry',
    summary: 'Set up monitoring, debug errors, and manage releases and source maps with Sentry Skills, remote MCP, and the CLI.',
    inputHint: 'Show me recent errors in this Sentry project.'
  },
  'stripe': {
    version: '1.1.0',
    name: 'Stripe',
    summary: 'Integrate payments and debug webhooks with Stripe’s remote MCP server, Agent Skills, and CLI.',
    inputHint: 'Walk me through testing my Stripe webhook locally.'
  },
  'dingtalk': {
    version: '1.0.0',
    name: 'DingTalk Workspace',
    summary: 'Work with DingTalk messages and documents using dws. An organization admin must enable access.',
    inputHint: 'Check that my DingTalk account is ready, then find this document.'
  },
  'tencent-meeting': {
    version: '1.0.0',
    name: 'Tencent Meeting',
    summary: 'Look up meetings, recordings, and attendance. Requires Tencent Meeting OAuth and account permissions.',
    inputHint: 'List my upcoming meetings in Tencent Meeting.'
  },
  'google-workspace': {
    version: '1.1.1',
    name: 'Google Workspace',
    summary: 'Work across Gmail, Drive, Docs, Calendar, and more with Google’s gwscli, Skills, and nine remote MCP servers.',
    inputHint: 'Find the most recently updated documents in my Google Drive.'
  },
  'notebooklm': {
    version: '1.0.0',
    name: 'Google NotebookLM (Gemini Notebook)',
    summary: 'Manage notebooks and sources with Google’s MCP server. This public preview requires a personal Google account.',
    inputHint: 'List my notebooks in Gemini Notebook.'
  },
  'obsidian': {
    version: '1.0.0',
    name: 'Obsidian',
    summary: 'Organize notes, properties, and canvases. Keep the Obsidian desktop app open with its CLI enabled.',
    inputHint: 'Organize the links and properties in this Obsidian note.'
  },
  'pandoc': {
    version: '1.0.0',
    name: 'Pandoc',
    summary: 'Convert Markdown, DOCX, HTML, and other document formats. PDF output requires a separate rendering engine.',
    inputHint: 'Convert this Markdown file to Word and keep the table of contents and citations.'
  },
  'quarto': {
    version: '1.0.0',
    name: 'Quarto',
    summary: 'Create reproducible reports, technical docs, and slides. Some code blocks require Python or R.',
    inputHint: 'Turn this draft analysis into a reproducible Quarto report.'
  },
  'ffmpeg': {
    version: '1.0.0',
    name: 'FFmpeg',
    summary: 'Inspect, convert, and trim media or extract audio tracks. Format support depends on your local FFmpeg build.',
    inputHint: 'Check this video’s codec and compress it into an MP4 I can share.'
  },
  'imagemagick': {
    version: '1.0.0',
    name: 'ImageMagick',
    summary: 'Resize, crop, convert, and combine images in batches with ImageMagick 7’s magick command.',
    inputHint: 'Scale these images down proportionally and make a contact sheet.'
  },
  'yt-dlp': {
    version: '1.0.0',
    name: 'yt-dlp',
    summary: 'Download audio and video you have permission to save. Some sites require FFmpeg, a login, or another runtime.',
    inputHint: 'List the available formats for this video without downloading it.'
  },
  'rclone': {
    version: '1.0.0',
    name: 'Rclone',
    summary: 'List, copy, and verify cloud files with a configured remote. Sync can delete files at the destination.',
    inputHint: 'Compare this local folder with my cloud folder and list the differences before syncing.'
  },
  'sqlite': {
    version: '1.0.0',
    name: 'SQLite',
    summary: 'Inspect and query local SQLite databases. Access is read-only by default and needs no cloud account.',
    inputHint: 'Show me the table schemas in this SQLite database in read-only mode.'
  },
  'duckdb': {
    version: '1.0.0',
    name: 'DuckDB',
    summary: 'Analyze local CSV, Parquet, and DuckDB data in read-only mode by default. Enable remote extensions as needed.',
    inputHint: 'Check the schema and missing values in this Parquet file.'
  },
  'httpie': {
    version: '1.0.0',
    name: 'HTTPie',
    summary: 'Build and troubleshoot HTTP API requests using your existing local authentication settings.',
    inputHint: 'Build a request for this API and preview it offline first.'
  },
  'chrome-devtools': {
    version: '1.0.0',
    name: 'Chrome DevTools',
    summary: 'Inspect console messages, network requests, and page performance with Chrome DevTools Skills, MCP, and the CLI.',
    inputHint: 'Find console errors and failed requests on my local development page.'
  },
  'figma': {
    version: '1.0.0',
    name: 'Figma',
    summary: 'Turn designs into code and edit the canvas with Figma workflows, remote MCP, and the Code Connect CLI.',
    inputHint: 'Show me the components and variables in this Figma design.'
  },
  'notion': {
    version: '1.0.0',
    name: 'Notion',
    summary: 'Search your workspace and manage documents and projects with Notion Skills, remote MCP, and the CLI.',
    inputHint: 'Find the latest plans and decisions for this project in Notion.'
  },
  'shopify': {
    version: '1.0.0',
    name: 'Shopify',
    summary: 'Search developer docs, inspect API schemas, and validate code with Shopify AI Toolkit Skills, Dev MCP, and the CLI.',
    inputHint: 'Verify the APIs and fields this Shopify app uses.'
  },
  'posthog': {
    version: '1.0.0',
    name: 'PostHog',
    summary: 'Analyze events, feature flags, and experiments with PostHog MCP and the CLI. Load Skills through MCP as needed.',
    inputHint: 'Show me the analytics dashboards in this PostHog project.'
  },
  'atlassian': {
    version: '1.0.0',
    name: 'Atlassian Rovo',
    summary: 'Work across Jira, Confluence, and Bitbucket with Atlassian MCP v2, Skills, and the Teamwork Graph CLI.',
    inputHint: 'Summarize recent Jira issues in this project and the related Confluence pages.'
  },
  'playwright': {
    version: '1.0.0',
    name: 'Microsoft Playwright',
    summary: 'Control a browser and test web pages with Microsoft’s Playwright MCP server, CLI, and Skill.',
    inputHint: 'Open this test page and check the login form and layout.'
  },
  'cloudbase': {
    version: '1.0.0',
    name: 'Tencent CloudBase',
    summary: 'Inspect cloud functions and services with CloudBase Skills, local and remote MCP servers, and the CLI.',
    inputHint: 'Check the health of the cloud functions and services in this CloudBase environment.'
  },
  'hubspot': {
    version: '1.0.0',
    name: 'HubSpot',
    summary: 'Work with HubSpot CRM and developer tools using MCP servers, the Agent and developer CLIs, and CRM Skills.',
    inputHint: 'List HubSpot deals closing this week that have no next step.'
  },
  'amap': {
    version: '1.0.1',
    name: 'Amap',
    summary: 'Find places, plan routes, and visualize maps with Amap MCP, the map interface CLI, and a Skill.',
    inputHint: 'Plan a public transit route from Beijing Railway Station to Zhongguancun.'
  },
  'slack': {
    version: '1.0.0',
    name: 'Slack',
    summary: 'Search conversations and build Slack apps with Slack’s remote MCP server, developer Skills, and CLI.',
    inputHint: 'Find recent Slack threads about this project and summarize the decisions.'
  },
  'google-maps': {
    version: '1.0.0',
    name: 'Google Maps',
    summary: 'Explore places and build map features with Google Maps MCP tools, Code Assist MCP, and developer Skills.',
    inputHint: 'Find nearby coffee shops and plan a walking route.'
  },
  'canva': {
    version: '1.0.0',
    name: 'Canva',
    summary: 'Find, create, edit, and export designs with Canva’s remote MCP server, 15 Skills, and CLI.',
    inputHint: 'Find the brand presentations I edited most recently in Canva.'
  },
  'linear': {
    version: '1.0.0',
    name: 'Linear',
    summary: 'Find and manage issues, projects, and comments with Linear’s remote MCP server.',
    inputHint: 'List the Linear issues currently assigned to me.'
  },
  'asana': {
    version: '1.0.0',
    name: 'Asana',
    summary: 'Manage tasks, projects, and workspaces with Asana MCP v2 and the Asana CLI.',
    inputHint: 'Which of my Asana tasks are due this week?'
  },
  'airtable': {
    version: '1.0.0',
    name: 'Airtable',
    summary: 'Search tables and read or update records with Airtable’s remote MCP server.',
    inputHint: 'List my Airtable bases and the tables in each one.'
  }
}
