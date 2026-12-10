defmodule Shop.App do
  alias Shop.Store

  def run(id) do
    saved = Store.save(id)
    helper(saved)
  end

  defp helper(n) do
    Logger.info("saved")
    n + 1
  end
end
