defmodule StowpotPhoenixBlog do
  use Application

  @uuid ~r/\A[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\z/i

  @impl true
  def start(_type, _args) do
    type_id = System.fetch_env!("STOWPOT_BLOG_TYPE_ID")

    unless valid_id?(type_id) do
      raise "Set STOWPOT_BLOG_TYPE_ID to the UUID of the Blog Post content type."
    end

    {:ok, client} =
      Stowpot.new(System.fetch_env!("STOWPOT_URL"), System.fetch_env!("STOWPOT_TOKEN"))

    Application.put_env(:stowpot_phoenix_blog, :blog, %{
      client: client,
      type_id: String.downcase(type_id),
      title: System.get_env("BLOG_TITLE", "My Stowpot blog"),
      description: System.get_env("BLOG_DESCRIPTION", "Writing and notes")
    })

    Supervisor.start_link([StowpotPhoenixBlog.Endpoint], strategy: :one_for_one)
  end

  def valid_id?(value), do: is_binary(value) and Regex.match?(@uuid, value)
end
