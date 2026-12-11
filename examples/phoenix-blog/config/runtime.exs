import Config

host =
  case System.get_env("BLOG_BIND", "127.0.0.1")
       |> String.to_charlist()
       |> :inet.parse_address() do
    {:ok, address} -> address
    _ -> raise "Set BLOG_BIND to the IP address Phoenix should listen on."
  end

port =
  case Integer.parse(System.get_env("PORT", "3000")) do
    {port, ""} when port in 1..65_535 -> port
    _ -> raise "Set PORT to a valid port number."
  end

config :stowpot_phoenix_blog, StowpotPhoenixBlog.Endpoint,
  http: [ip: host, port: port],
  secret_key_base: Base.encode64(:crypto.strong_rand_bytes(48))
