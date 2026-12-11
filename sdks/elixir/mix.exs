defmodule Stowpot.MixProject do
  use Mix.Project

  def project do
    [
      app: :stowpot,
      version: "0.1.0",
      elixir: "~> 1.18",
      description: "Elixir client for the Stowpot REST API",
      package: [
        licenses: ["AGPL-3.0-only"],
        links: %{"GitHub" => "https://github.com/kaskajp/stowpot"},
        files: ["lib", "mix.exs", "README.md", "LICENSE"]
      ],
      deps: [{:req, "~> 0.7.5"}]
    ]
  end
end
