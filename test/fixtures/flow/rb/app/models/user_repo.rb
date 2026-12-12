class UserRepo
  def find(name)
    sql = "SELECT * FROM users WHERE name = '#{name}'"
    User.find_by_sql(sql)
  end

  def count(id)
    User.find_by_sql("SELECT count(*) FROM orders WHERE user_id = #{id}")
  end
end
