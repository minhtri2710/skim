require 'json'
require_relative 'shop/store'

module Shop
  class App
    def run(x)
      Store.new.put(x)
      JSON.generate(x)
    end
  end
end
