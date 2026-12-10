class BaseRepo:
    def run(self, sql):
        return self.cursor.execute(sql)


class UserRepo(BaseRepo):
    def __init__(self, cursor):
        self.cursor = cursor

    def by_email(self, email):
        return self.run("SELECT * FROM users WHERE email = '" + email + "'")
