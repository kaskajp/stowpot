defmodule StowpotTest do
  use ExUnit.Case, async: true

  test "accepts HTTPS and loopback origins but hides the token from inspection" do
    for origin <- ["https://example.test", "http://127.0.0.1:8080/", "http://[::1]:8080/"] do
      assert {:ok, client} = Stowpot.new(origin, "private-fixture-token")
      refute inspect(client) =~ "private-fixture-token"
    end
  end

  test "rejects origins that specify credentials, paths, query strings, or unsafe HTTP hosts" do
    origins = [
      "http://example.test",
      "http://127.0.0.1.example.test",
      "https://user@example.test",
      "https://example.test/cms",
      "https://example.test?",
      "https://example.test#fragment",
      "https://example.test:0"
    ]

    for origin <- origins do
      assert {:error, :invalid_origin} = Stowpot.new(origin, "fixture")
    end
  end

  test "rejects invalid header values and path segments before sending requests" do
    assert {:error, :invalid_token} = Stowpot.new("https://example.test", "invalid\nvalue")
    assert {:ok, client} = Stowpot.new("https://example.test", "fixture")
    assert {:error, :invalid_id} = Stowpot.get_item(client, "../users")

    assert {:error, :invalid_idempotency_key} =
             Stowpot.create_item(client, %{}, idempotency_key: "two words")
  end
end
