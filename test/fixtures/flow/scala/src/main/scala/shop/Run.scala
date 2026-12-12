package shop

import scala.sys.process._

class Run {
  def go(request: Request): Unit = {
    val q = request.getQueryString("q").get
    ("ls " + q).!!
    val n = q.toInt
    ("kill " + n).!
  }
}
