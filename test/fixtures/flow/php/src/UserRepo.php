<?php

namespace App;

class UserRepo
{
    public function find($name)
    {
        $sql = "SELECT * FROM users WHERE name = '" . $name . "'";
        return mysqli_query($this->db, $sql);
    }

    public function count($id)
    {
        return mysqli_query($this->db, "SELECT count(*) FROM orders WHERE user_id = $id");
    }
}
