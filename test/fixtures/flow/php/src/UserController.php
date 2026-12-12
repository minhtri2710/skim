<?php

namespace App;

require_once __DIR__ . '/UserRepo.php';

class UserController
{
    public function show()
    {
        $name = $_GET['name'];
        if ($name === null) {
            return;
        }
        $repo = new UserRepo();
        $repo->count(intval($_GET['id']));
        $repo->find($name);
    }
}
