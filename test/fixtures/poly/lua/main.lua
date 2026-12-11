local orders = require("shop.orders")
local util = require("shop.util")

local function run()
  local total = orders.total({ 1, 2 })
  util.log(total)
  return total
end

run()
