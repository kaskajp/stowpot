defmodule StowpotPhoenixBlog.MixProject do
  use Mix.Project

  def project do
    [
      app: :stowpot_phoenix_blog,
      version: "0.1.0",
      elixir: "~> 1.18",
      deps: [
        {:stowpot, "~> 0.1.0"},
        {:phoenix, "~> 1.8.17"},
        {:bandit, "~> 1.16"},
        {:phoenix_html, "~> 4.4"}
      ]
    ]
  end

  def application do
    [mod: {StowpotPhoenixBlog, []}, extra_applications: [:logger, :crypto]]
  end
end
