require_relative "../models/user_repo"

class UsersController
  def show
    name = params[:name]
    return if name.nil?
    repo = UserRepo.new
    repo.count(params[:id].to_i)
    repo.find(name)
  end
end
