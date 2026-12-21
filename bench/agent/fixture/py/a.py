class A:
    class B:
        def m(self):
            return 1

def m():
    return 2

def caller():
    return A.B().m() + m()
