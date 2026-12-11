defmodule Stowpot.Error do
  @moduledoc "An HTTP error returned by the Stowpot REST API."

  defexception [:status, :code, :field, message: "Stowpot request failed"]

  @type t :: %__MODULE__{
          status: pos_integer(),
          code: String.t() | nil,
          field: String.t() | nil,
          message: String.t()
        }
end
