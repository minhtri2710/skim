local M = {}

function M.total(items)
  local sum = 0
  for _, v in ipairs(items) do
    sum = sum + v
  end
  return M.round(sum)
end

function M.round(n)
  return math.floor(n + 0.5)
end

return M
