defmodule StowpotPhoenixBlog.Router do
  use Phoenix.Router

  scope "/", StowpotPhoenixBlog do
    get("/", Blog, :index)
    get("/posts/:id", Blog, :post)
  end
end
