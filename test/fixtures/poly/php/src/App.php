<?php
namespace App;

use App\Models\Store;

class App {
    public function run($x) {
        $s = new Store();
        $s->put($x);
        helper();
    }
}

function helper() {}
