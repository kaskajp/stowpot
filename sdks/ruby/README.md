# Stowpot Ruby SDK

Requires Ruby 3.2 or later and works in Rails. Add the package to your Rails app after the RubyGems release:

```sh
bundle add stowpot
```

```ruby
cms = Stowpot::Client.new(base_url: ENV.fetch("STOWPOT_URL"), token: ENV.fetch("STOWPOT_TOKEN"))
page = cms.list_items(q: "garage", limit: 20)
```

Use the returned `next_cursor` to continue a list. A Stowpot API failure raises `Stowpot::Error` with `status`, `code`, and `field`. For a checkout preview, use a Bundler path dependency or build the gem with `gem build stowpot.gemspec`.
