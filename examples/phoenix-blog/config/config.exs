import Config

config :stowpot_phoenix_blog, StowpotPhoenixBlog.Endpoint,
  adapter: Bandit.PhoenixAdapter,
  render_errors: [formats: [html: StowpotPhoenixBlog.ErrorHTML], layout: false]
