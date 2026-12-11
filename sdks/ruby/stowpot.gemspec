Gem::Specification.new do |spec|
  spec.name = "stowpot"
  spec.version = "0.1.0"
  spec.summary = "Ruby and Rails client for the Stowpot REST API"
  spec.authors = ["Stowpot contributors"]
  spec.homepage = "https://stowpot.com"
  spec.license = "AGPL-3.0-only"
  spec.required_ruby_version = ">= 3.2"
  spec.files = Dir["lib/**/*.rb", "README.md", "LICENSE"]
  spec.require_paths = ["lib"]
end
