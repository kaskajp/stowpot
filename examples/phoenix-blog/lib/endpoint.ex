defmodule StowpotPhoenixBlog.Endpoint do
  use Phoenix.Endpoint, otp_app: :stowpot_phoenix_blog

  plug(Plug.Static, at: "/", from: :stowpot_phoenix_blog, only: ["blog.css"])
  plug(StowpotPhoenixBlog.Router)
end

defmodule StowpotPhoenixBlog.ErrorHTML do
  def render(template, _assigns), do: Phoenix.Controller.status_message_from_template(template)
end
